#include "stdafx.h"

#include "logger.h"
#include "pe_image.h"
#include "storage_manager.h"
#include "symbol_enum.h"
#include "var_init_once.h"

void MySysFreeString(BSTR bstrString) {
    // Avoid having oleaut32.dll in the import table, since it might not be
    // available in all cases, e.g. sandboxed processes.
    using SysFreeString_t = decltype(&SysFreeString);

    LOAD_LIBRARY_GET_PROC_ADDRESS_ONCE(
        SysFreeString_t, pSysFreeString, L"oleaut32.dll",
        LOAD_LIBRARY_SEARCH_SYSTEM32, "SysFreeString");

    if (!pSysFreeString) {
        LOG(L"Failed to get SysFreeString, skipping");
        return;
    }

    pSysFreeString(bstrString);
}

namespace {

struct SymbolServerContext {
    SymbolEnum::Callbacks* callbacks;
    bool customSymbolServer;
};

// Created on first use rather than as a global, since the ThreadLocal
// constructor allocates an FLS slot and throws if that fails, and a global
// would run it during DLL_PROCESS_ATTACH in every injected process.
SymbolServerContext*& GetThreadSymbolServerContext() {
    STATIC_INIT_ONCE(ThreadLocal<SymbolServerContext*>, s);
    return *s;
}

// The msdia import table is process-wide, and the patch in LoadMsdia is applied
// on every msdia load. Held while the entry is unprotected, written and
// reprotected, so that a concurrent patch can't capture the temporary
// PAGE_READWRITE as the protection to restore and then write to a page the
// other thread has already made read-only.
wil::srwlock g_msdiaPatchLock;

std::wstring GetSymbolsSearchPath(PCWSTR symbolServer) {
    PCWSTR defaultSymbolServer = L"https://msdl.microsoft.com/download/symbols";

    std::wstring symSearchPath = L"srv*";
    symSearchPath += StorageManager::GetInstance().GetEffectiveSymbolsPath();
    symSearchPath += L'*';
    symSearchPath += symbolServer ? symbolServer : defaultSymbolServer;

    return symSearchPath;
}

// Logs the lines framed by asterisks, one log call per line, since log viewers
// may show each debug output string as a single line.
void LogNoticeBox(std::initializer_list<PCWSTR> lines) {
    size_t width = 0;
    for (PCWSTR line : lines) {
        size_t lineLen = wcslen(line);
        if (lineLen > width) {
            width = lineLen;
        }
    }

    std::wstring border(width + 4, L'*');

    LOG(L"%s", border.c_str());
    for (PCWSTR line : lines) {
        LOG(L"* %-*s *", wil::safe_cast<int>(width), line);
    }
    LOG(L"%s", border.c_str());
}

void LogSymbolServerEvent(PCSTR msg, bool customSymbolServer) {
    // Trim leading and trailing whitespace and control characters (mainly \b
    // which is used for console output).

    PCSTR p = msg;
    while (*p != '\0' && (isspace(static_cast<unsigned char>(*p)) ||
                          iscntrl(static_cast<unsigned char>(*p)))) {
        p++;
    }

    if (*p == '\0') {
        return;
    }

    size_t len = strlen(p);
    while (len > 0 && (isspace(static_cast<unsigned char>(p[len - 1])) ||
                       iscntrl(static_cast<unsigned char>(p[len - 1])))) {
        len--;
    }

    VERBOSE(L"%.*S", wil::safe_cast<int>(len), p);

    constexpr char resultPrefix[] = "RESULT: 0x";
    constexpr size_t resultPrefixLen = ARRAYSIZE(resultPrefix) - 1;

    PCSTR result = strstr(p, resultPrefix);
    if (!result) {
        return;
    }

    switch (strtoul(result + resultPrefixLen, nullptr, 16)) {
        // ERROR_INTERNET_CANNOT_CONNECT, ERROR_INTERNET_NAME_NOT_RESOLVED.
        case 0x800C2EFD:
        case 0x800C2EE7:
            LogNoticeBox({
                L"SYMBOL DOWNLOAD FAILED: CANNOT CONNECT TO THE SYMBOL SERVER",
                L"",
                L"The symbols required by the mod could not be downloaded",
                L"because the connection to the symbol server failed. Check",
                L"the internet connection and the network settings (such as",
                L"DNS and proxy), and make sure that no firewall or security",
                L"software blocks the connection.",
            });
            break;

        // HTTP_STATUS_NOT_FOUND.
        case 0x80190194:
            if (customSymbolServer) {
                LogNoticeBox({
                    L"SYMBOL DOWNLOAD FAILED: SYMBOLS ARE NOT AVAILABLE",
                    L"",
                    L"The symbol server specified by the mod doesn't have the",
                    L"symbols required by the mod. Most likely, the symbols",
                    L"for this version of the module haven't been published",
                    L"there yet. Wait until the symbols are published, or",
                    L"switch to a different version of the module.",
                });
            } else {
                LogNoticeBox({
                    L"SYMBOL DOWNLOAD FAILED: SYMBOLS ARE NOT AVAILABLE",
                    L"",
                    L"The symbol server doesn't have the symbols required by",
                    L"the mod. Most likely, Microsoft hasn't published the",
                    L"symbols for this Windows build yet. Wait until the",
                    L"symbols are published, or switch to a different Windows",
                    L"build, for example by uninstalling the latest update.",
                });
            }
            break;
    }
}

int PercentFromSymbolServerEvent(PCSTR msg) {
    size_t msgLen = strlen(msg);
    while (msgLen > 0 && isspace(static_cast<unsigned char>(msg[msgLen - 1]))) {
        msgLen--;
    }

    constexpr char suffix[] = " percent";
    constexpr size_t suffixLen = ARRAYSIZE(suffix) - 1;

    if (msgLen <= suffixLen ||
        strncmp(suffix, msg + msgLen - suffixLen, suffixLen) != 0) {
        return -1;
    }

    char percentStr[] = "000";
    int digitsCount = 0;

    for (size_t i = 1; i <= 3; i++) {
        if (i > msgLen - suffixLen) {
            break;
        }

        char p = msg[msgLen - suffixLen - i];
        if (p < '0' || p > '9') {
            break;
        }

        percentStr[3 - i] = p;
        digitsCount++;
    }

    if (digitsCount == 0) {
        return -1;
    }

    int percent = (percentStr[0] - '0') * 100 + (percentStr[1] - '0') * 10 +
                  (percentStr[2] - '0');
    if (percent > 100) {
        return -1;
    }

    return percent;
}

// Invoked from symsrv frames, which aren't prepared for an exception to unwind
// through them, so nothing may escape. Both the caller-supplied callbacks and
// logging can throw. FALSE leaves the action unhandled, which symsrv takes as
// no cancellation request and no event handling.
BOOL CALLBACK SymbolServerCallback(UINT_PTR action,
                                   ULONG64 data,
                                   ULONG64 context) noexcept try {
    SymbolServerContext* serverContext = GetThreadSymbolServerContext();
    if (!serverContext) {
        return FALSE;
    }

    SymbolEnum::Callbacks* callbacks = serverContext->callbacks;

    switch (action) {
        case SSRVACTION_QUERYCANCEL: {
            if (callbacks->queryCancel) {
                ULONG64* doCancel = (ULONG64*)data;
                *doCancel = callbacks->queryCancel();
                return TRUE;
            }
            return FALSE;
        }

        case SSRVACTION_EVENT: {
            IMAGEHLP_CBA_EVENT* evt = (IMAGEHLP_CBA_EVENT*)data;
            LogSymbolServerEvent(evt->desc, serverContext->customSymbolServer);
            int percent = PercentFromSymbolServerEvent(evt->desc);
            if (percent >= 0 && callbacks->notifyProgress) {
                callbacks->notifyProgress(percent);
            }
            return TRUE;
        }
    }

    return FALSE;
} catch (const std::exception& e) {
    LOG(L"Symbol server callback failed: %S", e.what());
    return FALSE;
} catch (...) {
    LOG(L"Symbol server callback failed");
    return FALSE;
}

// msdia calls these, so, as with SymbolServerCallback, an exception must not
// escape into its frames. The methods are marked noexcept to have the compiler
// enforce it.
struct DiaLoadCallback : public IDiaLoadCallback2 {
    HRESULT STDMETHODCALLTYPE
    QueryInterface(REFIID riid, void** ppvObject) noexcept override {
        if (riid == __uuidof(IUnknown) || riid == __uuidof(IDiaLoadCallback)) {
            *ppvObject = static_cast<IDiaLoadCallback*>(this);
            return S_OK;
        } else if (riid == __uuidof(IDiaLoadCallback2)) {
            *ppvObject = static_cast<IDiaLoadCallback2*>(this);
            return S_OK;
        }
        *ppvObject = nullptr;
        return E_NOINTERFACE;
    }

    ULONG STDMETHODCALLTYPE AddRef() noexcept override {
        return 2;  // On stack
    }

    ULONG STDMETHODCALLTYPE Release() noexcept override {
        return 1;  // On stack
    }

    HRESULT STDMETHODCALLTYPE NotifyDebugDir(BOOL fExecutable,
                                             DWORD cbData,
                                             BYTE* pbData) noexcept override {
        // VERBOSE(L"Debug directory found in %s file",
        //         fExecutable ? L"exe" : L"dbg");
        return S_OK;
    }

    HRESULT STDMETHODCALLTYPE
    NotifyOpenDBG(LPCOLESTR dbgPath, HRESULT resultCode) noexcept override try {
        VERBOSE(L"Opened dbg file %s: %s (%08X)", dbgPath,
                resultCode == S_OK ? L"success" : L"error", resultCode);
        return S_OK;
    } catch (...) {
        // Only logging can throw here, so there's nothing left to report it
        // with.
        return S_OK;
    }

    HRESULT STDMETHODCALLTYPE
    NotifyOpenPDB(LPCOLESTR pdbPath, HRESULT resultCode) noexcept override try {
        VERBOSE(L"Opened pdb file %s: %s (%08X)", pdbPath,
                resultCode == S_OK ? L"success" : L"error", resultCode);
        return S_OK;
    } catch (...) {
        return S_OK;
    }

    // Only use explicitly specified search paths, restrict all but symbol
    // server access:
    HRESULT STDMETHODCALLTYPE RestrictRegistryAccess() noexcept override {
        return E_FAIL;
    }
    HRESULT STDMETHODCALLTYPE RestrictSymbolServerAccess() noexcept override {
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE RestrictOriginalPathAccess() noexcept override {
        return E_FAIL;
    }
    HRESULT STDMETHODCALLTYPE RestrictReferencePathAccess() noexcept override {
        return E_FAIL;
    }
    HRESULT STDMETHODCALLTYPE RestrictDBGAccess() noexcept override {
        return E_FAIL;
    }
    HRESULT STDMETHODCALLTYPE RestrictSystemRootAccess() noexcept override {
        return E_FAIL;
    }
};

HMODULE WINAPI MsdiaLoadLibraryExWHook(LPCWSTR lpLibFileName,
                                       HANDLE hFile,
                                       DWORD dwFlags) noexcept {
    if (wcscmp(lpLibFileName, L"SYMSRV.DLL") != 0) {
        return LoadLibraryExW(lpLibFileName, hFile, dwFlags);
    }

    try {
        auto enginePath = StorageManager::GetInstance().GetEnginePath();

        DWORD dwNewFlags = dwFlags;
        dwNewFlags |= LOAD_WITH_ALTERED_SEARCH_PATH;

        // Strip flags incompatible with LOAD_WITH_ALTERED_SEARCH_PATH.
        dwNewFlags &= ~LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR;
        dwNewFlags &= ~LOAD_LIBRARY_SEARCH_APPLICATION_DIR;
        dwNewFlags &= ~LOAD_LIBRARY_SEARCH_USER_DIRS;
        dwNewFlags &= ~LOAD_LIBRARY_SEARCH_SYSTEM32;
        dwNewFlags &= ~LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;

        auto symsrvPath = enginePath / L"symsrv_windhawk.dll";
        HMODULE symsrvModule =
            LoadLibraryExW(symsrvPath.c_str(), hFile, dwNewFlags);
        if (!symsrvModule) {
            DWORD error = GetLastError();
            LOG(L"Couldn't load symsrv: %u", error);
            SetLastError(error);
            return symsrvModule;
        }

        PSYMBOLSERVERSETOPTIONSPROC pSymbolServerSetOptions =
            reinterpret_cast<PSYMBOLSERVERSETOPTIONSPROC>(
                GetProcAddress(symsrvModule, "SymbolServerSetOptions"));
        if (pSymbolServerSetOptions) {
            pSymbolServerSetOptions(SSRVOPT_UNATTENDED, TRUE);
            pSymbolServerSetOptions(SSRVOPT_CALLBACK,
                                    (ULONG_PTR)SymbolServerCallback);
            pSymbolServerSetOptions(SSRVOPT_TRACE, TRUE);
        } else {
            LOG(L"Couldn't find SymbolServerSetOptions");
        }

        return symsrvModule;
    } catch (const std::exception& e) {
        LOG(L"Couldn't load symsrv: %S", e.what());
        SetLastError(ERROR_MOD_NOT_FOUND);
        return nullptr;
    } catch (...) {
        LOG(L"Couldn't load symsrv");
        SetLastError(ERROR_MOD_NOT_FOUND);
        return nullptr;
    }
}

// Every downloaded PDB version stays in the symbols folder, and a module such
// as chrome.dll gets a new multi-GB PDB with each update. Opening a PDB marks
// its version folder as used, and deletes the versions of the same PDB that
// weren't used for this long. The delay spares a version that another process
// is downloading or about to open.
constexpr LONGLONG kUnusedPdbVersionMaxAge = wil::filetime_duration::one_day;

bool PathsEqual(std::wstring_view path1, std::wstring_view path2) {
    return CompareStringOrdinal(
               path1.data(), wil::safe_cast<int>(path1.length()), path2.data(),
               wil::safe_cast<int>(path2.length()), TRUE) == CSTR_EQUAL;
}

// A symbol store names a PDB version folder after the PDB's GUID and age in
// hex.
bool IsPdbVersionFolderName(std::wstring_view name) {
    return name.length() > 32 && name.length() <= 40 &&
           name.find_first_not_of(L"0123456789ABCDEFabcdef") == name.npos;
}

// The symbols folder is writable by every target process, which can plant a
// reparse point in it to redirect a privileged process that deletes or modifies
// an item there. Thus, an item is only modified through a handle verified to be
// at the expected final path, and not to be a reparse point itself.
wil::unique_hfile OpenSymbolsFolderItem(const std::filesystem::path& path,
                                        std::wstring_view expectedFinalPath,
                                        DWORD desiredAccess,
                                        FILE_BASIC_INFO* basicInfo) {
    wil::unique_hfile file(CreateFile(
        path.c_str(), desiredAccess | FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, nullptr,
        OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
    if (!file ||
        !GetFileInformationByHandleEx(file.get(), FileBasicInfo, basicInfo,
                                      sizeof(*basicInfo)) ||
        (basicInfo->FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT)) {
        return {};
    }

    std::wstring finalPath;
    if (FAILED(wil::GetFinalPathNameByHandleW(file.get(), finalPath)) ||
        !PathsEqual(finalPath, expectedFinalPath)) {
        return {};
    }

    return file;
}

bool DeleteByHandle(HANDLE file) {
    FILE_DISPOSITION_INFO dispositionInfo = {TRUE};
    return !!SetFileInformationByHandle(
        file, FileDispositionInfo, &dispositionInfo, sizeof(dispositionInfo));
}

// Deletes a PDB version folder that wasn't used recently and holds only files.
// A file that another process has open stops the deletion, leaving the rest
// for a later cleanup.
void DeleteUnusedPdbVersion(const std::filesystem::path& path,
                            const std::wstring& finalPath,
                            LONGLONG now) {
    FILE_BASIC_INFO basicInfo;
    wil::unique_hfile folder =
        OpenSymbolsFolderItem(path, finalPath, DELETE, &basicInfo);
    if (!folder || !(basicInfo.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) ||
        now - basicInfo.LastWriteTime.QuadPart < kUnusedPdbVersionMaxAge) {
        return;
    }

    for (const auto& entry : std::filesystem::directory_iterator(path)) {
        wil::unique_hfile file = OpenSymbolsFolderItem(
            entry.path(), finalPath + L'\\' + entry.path().filename().native(),
            DELETE, &basicInfo);
        if (!file || (basicInfo.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) ||
            !DeleteByHandle(file.get())) {
            return;
        }
    }

    if (DeleteByHandle(folder.get())) {
        VERBOSE(L"Deleted unused symbols: %s", path.c_str());
    }
}

void CleanUpUnusedPdbVersions(const std::filesystem::path& pdbPath) noexcept
    try {
    auto& storageManager = StorageManager::GetInstance();

    auto settings = storageManager.GetAppConfig(L"Settings");
    if (settings->GetInt(L"DisableSymbolsCleanup").value_or(0)) {
        return;
    }

    // The store layout is <symbols>\<pdb name>\<pdb version>\<pdb name>.
    auto symbolsPath = storageManager.GetEffectiveSymbolsPath();
    auto versionPath = pdbPath.parent_path();
    auto pdbFolderPath = versionPath.parent_path();
    if (!PathsEqual(pdbFolderPath.parent_path().native(),
                    symbolsPath.native())) {
        return;
    }

    // The symbols folder itself may be relocated with a reparse point, so its
    // final path is resolved rather than expected.
    wil::unique_hfile symbolsFolder(CreateFile(
        symbolsPath.c_str(), FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, nullptr,
        OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, nullptr));
    THROW_LAST_ERROR_IF(!symbolsFolder);

    std::wstring pdbFolderFinalPath =
        wil::GetFinalPathNameByHandleW<std::wstring>(symbolsFolder.get()) +
        L'\\' + pdbFolderPath.filename().native();

    FILETIME now = wil::filetime::get_system_time();

    FILE_BASIC_INFO basicInfo;
    wil::unique_hfile versionFolder = OpenSymbolsFolderItem(
        versionPath,
        pdbFolderFinalPath + L'\\' + versionPath.filename().native(),
        FILE_WRITE_ATTRIBUTES, &basicInfo);
    if (versionFolder) {
        SetFileTime(versionFolder.get(), nullptr, nullptr, &now);
    }

    for (const auto& entry :
         std::filesystem::directory_iterator(pdbFolderPath)) {
        std::wstring name = entry.path().filename();
        if (PathsEqual(name, versionPath.filename().native()) ||
            !IsPdbVersionFolderName(name)) {
            continue;
        }

        DeleteUnusedPdbVersion(entry.path(), pdbFolderFinalPath + L'\\' + name,
                               wil::filetime::to_int64(now));
    }
} catch (const std::exception& e) {
    LOG(L"Couldn't clean up unused symbols: %S", e.what());
} catch (...) {
    LOG(L"Couldn't clean up unused symbols");
}

// Leading fields of a hybrid image's CHPE metadata, laid out the same way in
// IMAGE_CHPE_METADATA_X86 and IMAGE_ARM64EC_METADATA.
struct ChpeMetadataHeader {
    ULONG Version;
    ULONG CodeMapRva;
    ULONG CodeMapCount;
};

// CHPE metadata versions with a known layout: 1-3 for the x86 flavor, 1-2 for
// the ARM64EC flavor. Metadata that declares anything else is ignored, which
// costs the arch= symbol prefixes but never misreads the image.
constexpr ULONG kChpeMetadataMinVersion = 1;
constexpr ULONG kChpeMetadataMaxVersionX86 = 3;
constexpr ULONG kChpeMetadataMaxVersionArm64ec = 2;

template <typename IMAGE_NT_HEADERS_T, typename IMAGE_LOAD_CONFIG_DIRECTORY_T>
std::optional<std::span<const SymbolEnum::IMAGE_CHPE_RANGE_ENTRY>>
GetChpeRanges(const IMAGE_DOS_HEADER* dosHeader,
              const IMAGE_NT_HEADERS_T* ntHeader) {
    auto* opt = &ntHeader->OptionalHeader;

    if (opt->NumberOfRvaAndSizes <= IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG ||
        !opt->DataDirectory[IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG].VirtualAddress) {
        return std::nullopt;
    }

    ULONG imageSize = opt->SizeOfImage;

    // Bounds a span of `size` bytes at `rva` to the loaded image, so that a
    // header field which isn't laid out as expected can't send a read outside
    // it.
    auto rvaToPtr = [dosHeader, imageSize](ULONG rva,
                                           ULONG size) -> const char* {
        if (rva >= imageSize || size > imageSize - rva) {
            return nullptr;
        }

        return (const char*)dosHeader + rva;
    };

    DWORD directorySize =
        opt->DataDirectory[IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG].Size;

    constexpr DWORD kMinSize =
        offsetof(IMAGE_LOAD_CONFIG_DIRECTORY_T, CHPEMetadataPointer) +
        sizeof(IMAGE_LOAD_CONFIG_DIRECTORY_T::CHPEMetadataPointer);

    auto* cfg = (const IMAGE_LOAD_CONFIG_DIRECTORY_T*)rvaToPtr(
        opt->DataDirectory[IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG].VirtualAddress,
        kMinSize);

    if (!cfg || directorySize < kMinSize || cfg->Size < kMinSize) {
        return std::nullopt;
    }

    if (!cfg->CHPEMetadataPointer) {
        return std::nullopt;
    }

    // CHPEMetadataPointer holds a VA, already relocated in the loaded image.
    ULONGLONG metadataVa = cfg->CHPEMetadataPointer;
    ULONGLONG imageBase = opt->ImageBase;
    if (metadataVa < imageBase || metadataVa - imageBase >= imageSize) {
        return std::nullopt;
    }

    // Either IMAGE_CHPE_METADATA_X86 or IMAGE_ARM64EC_METADATA.
    auto* metadata = (const ChpeMetadataHeader*)rvaToPtr(
        (ULONG)(metadataVa - imageBase), sizeof(ChpeMetadataHeader));
    if (!metadata) {
        return std::nullopt;
    }

    constexpr ULONG kMaxVersion =
        std::is_same_v<IMAGE_NT_HEADERS_T, IMAGE_NT_HEADERS32>
            ? kChpeMetadataMaxVersionX86
            : kChpeMetadataMaxVersionArm64ec;

    if (metadata->Version < kChpeMetadataMinVersion ||
        metadata->Version > kMaxVersion) {
        return std::nullopt;
    }

    ULONG codeMapCount = metadata->CodeMapCount;
    constexpr ULONG kEntrySize = sizeof(SymbolEnum::IMAGE_CHPE_RANGE_ENTRY);
    if (codeMapCount > imageSize / kEntrySize) {
        return std::nullopt;
    }

    auto* codeMap = (const SymbolEnum::IMAGE_CHPE_RANGE_ENTRY*)rvaToPtr(
        metadata->CodeMapRva, codeMapCount * kEntrySize);
    if (!codeMap) {
        return std::nullopt;
    }

    return std::span(codeMap, codeMapCount);
}

}  // namespace

SymbolEnum::SymbolEnum(HMODULE moduleBase,
                       PCWSTR symbolServer,
                       UndecorateMode undecorateMode,
                       Callbacks callbacks)
    : SymbolEnum(wil::GetModuleFileName<std::wstring>(moduleBase).c_str(),
                 moduleBase ? moduleBase : GetModuleHandleW(nullptr),
                 symbolServer,
                 undecorateMode,
                 std::move(callbacks)) {}

SymbolEnum::SymbolEnum(PCWSTR modulePath,
                       HMODULE moduleBase,
                       PCWSTR symbolServer,
                       UndecorateMode undecorateMode,
                       Callbacks callbacks)
    : m_moduleBase(moduleBase), m_undecorateMode(undecorateMode) {
    InitModuleInfo(moduleBase);

    wil::com_ptr<IDiaDataSource> diaSource = LoadMsdia();

    std::wstring symSearchPath = GetSymbolsSearchPath(symbolServer);

    SymbolServerContext symbolServerContext{
        .callbacks = &callbacks,
        .customSymbolServer = symbolServer != nullptr,
    };
    GetThreadSymbolServerContext() = &symbolServerContext;
    auto msdiaCallbacksCleanup =
        wil::scope_exit([] { GetThreadSymbolServerContext() = nullptr; });

    DiaLoadCallback diaLoadCallback;
    THROW_IF_FAILED(diaSource->loadDataForExe(modulePath, symSearchPath.c_str(),
                                              &diaLoadCallback));

    wil::com_ptr<IDiaSession> diaSession;
    THROW_IF_FAILED(diaSource->openSession(&diaSession));

    THROW_IF_FAILED(diaSession->get_globalScope(&m_diaGlobal));

    my_unique_bstr pdbPath;
    if (m_diaGlobal->get_symbolsFileName(&pdbPath) == S_OK && pdbPath) {
        CleanUpUnusedPdbVersions(pdbPath.get());
    }

    THROW_IF_FAILED(
        m_diaGlobal->findChildren(kSymTags[0], nullptr, nsNone, &m_diaSymbols));
}

std::optional<SymbolEnum::Symbol> SymbolEnum::GetNextSymbol() {
    while (true) {
        wil::com_ptr<IDiaSymbol> diaSymbol;
        ULONG count = 0;
        HRESULT hr = m_diaSymbols->Next(1, &diaSymbol, &count);
        THROW_IF_FAILED(hr);

        if (hr == S_FALSE || count == 0) {
            m_symTagIndex++;
            if (m_symTagIndex < ARRAYSIZE(kSymTags)) {
                THROW_IF_FAILED(m_diaGlobal->findChildren(
                    kSymTags[m_symTagIndex], nullptr, nsNone, &m_diaSymbols));
                continue;
            }

            return std::nullopt;
        }

        DWORD currentSymbolRva;
        hr = diaSymbol->get_relativeVirtualAddress(&currentSymbolRva);
        THROW_IF_FAILED(hr);
        if (hr == S_FALSE) {
            continue;  // no RVA
        }

        // The PDB isn't trusted: the folder it's cached in is writable by every
        // target process, so a planted PDB can declare any RVA. An RVA outside
        // the image would hand out an address of the PDB writer's choosing,
        // which mods use as is and which HookSymbols turns into a hook target.
        if (currentSymbolRva >= m_moduleInfo.imageSize) {
            // A crafted PDB can hold any number of these.
            if (!m_loggedOutOfBoundsRva) {
                m_loggedOutOfBoundsRva = true;
                LOG(L"Ignoring symbols with an out of bounds RVA");
            }
            continue;
        }

        hr = diaSymbol->get_name(&m_currentSymbolName);
        THROW_IF_FAILED(hr);
        if (hr == S_FALSE) {
            m_currentSymbolName.reset();  // no name
        }

        PCWSTR currentSymbolNameUndecoratedPrefix1 = L"";
        PCWSTR currentSymbolNameUndecoratedPrefix2 = L"";

        // Temporary compatibility code.
        if (m_undecorateMode == UndecorateMode::OldVersionCompatible) {
            // get_undecoratedName uses 0x20800 as flags:
            // * UNDNAME_32_BIT_DECODE (0x800)
            // * UNDNAME_NO_PTR64 (0x20000)
            // For some reason, the old msdia version still included ptr64 in
            // the output. For compatibility, use get_undecoratedNameEx and
            // don't pass this flag.
            constexpr DWORD kUndname32BitDecode = 0x800;
            hr = diaSymbol->get_undecoratedNameEx(
                kUndname32BitDecode, &m_currentSymbolNameUndecorated);
        } else if (m_undecorateMode == UndecorateMode::Default) {
            hr =
                diaSymbol->get_undecoratedName(&m_currentSymbolNameUndecorated);
        } else {
            m_currentSymbolNameUndecorated.reset();
            hr = S_OK;
        }
        THROW_IF_FAILED(hr);
        if (hr == S_FALSE) {
            m_currentSymbolNameUndecorated.reset();  // no name
        } else if (m_currentSymbolNameUndecorated) {
            // For hybrid binaries, add an arch=x\ prefix.
            if (m_moduleInfo.isHybrid) {
                bool is32Bit =
                    m_moduleInfo.magic == IMAGE_NT_OPTIONAL_HDR32_MAGIC;
                for (const auto& range : m_moduleInfo.chpeRanges) {
                    ULONG start = is32Bit ? (range.StartOffset & ~1)
                                          : (range.StartOffset & ~3);
                    if (currentSymbolRva < start ||
                        currentSymbolRva >= start + range.Length) {
                        continue;
                    }

                    if (is32Bit) {
                        constexpr PCWSTR prefixes[] = {
#if defined(_M_IX86)
                            L"",
#else
                            L"arch=x86\\",
#endif
#if defined(_M_ARM64)
                            L"",
#else
                            L"arch=ARM64\\",
#endif
                        };
                        currentSymbolNameUndecoratedPrefix1 =
                            prefixes[range.StartOffset & 1];
                    } else {
                        constexpr PCWSTR prefixes[] = {
#if defined(_M_ARM64)
                            L"",
#else
                            L"arch=ARM64\\",
#endif
                            L"arch=ARM64EC\\",
#if defined(_M_X64)
                            L"",
#else
                            L"arch=x64\\",
#endif
                            L"arch=3\\",
                        };
                        currentSymbolNameUndecoratedPrefix1 =
                            prefixes[range.StartOffset & 3];
                    }

                    break;
                }
            }

            // For ARM64EC binaries, functions with native and ARM64EC versions
            // have the same undecorated names. The only difference between them
            // is the "$$h" tag. This tag is mentioned here:
            // https://learn.microsoft.com/en-us/cpp/build/reference/decorated-names?view=msvc-170
            // An example from comctl32.dll version 6.10.22621.4825:
            // Decorated, native:
            // ??1CLink@@UEAA@XZ
            // Decorated, ARM64EC:
            // ??1CLink@@$$hUEAA@XZ
            // Undecorated (in both cases):
            // public: virtual __cdecl CLink::~CLink(void)
            //
            // To be able to disambiguate between these two undecorated names,
            // we add a prefix to the ARM64EC undecorated name. In the above
            // example, it becomes:
            // tag=ARM64EC\public: virtual __cdecl CLink::~CLink(void)
            //
            // The "\" symbol was chosen after looking for an ASCII character
            // that's not being used in symbol names. It looks like the only
            // three such characters in the ASCII range of 0x21-0x7E are: " ; \.
            // Note: The # character doesn't seem to be used outside of ARM64
            // symbols, but it's being used extensively as an ARM64-related
            // marker in hybrid binaries.
            //
            // Below is a simplistic check that only checks that the "$$h"
            // string is present in the symbol name. Hopefully it's good enough
            // so that full parsing of the decorated name is not needed.
            bool isArm64Ec =
                m_currentSymbolName &&
                wcsstr(m_currentSymbolName.get(), L"$$h") != nullptr;
            if (isArm64Ec) {
                currentSymbolNameUndecoratedPrefix2 = L"tag=ARM64EC\\";
            }
        }

        PCWSTR currentSymbolNameUndecorated;
        if (!*currentSymbolNameUndecoratedPrefix1 &&
            !*currentSymbolNameUndecoratedPrefix2) {
            currentSymbolNameUndecorated = m_currentSymbolNameUndecorated.get();
        } else {
            m_currentSymbolNameUndecoratedWithPrefixes =
                currentSymbolNameUndecoratedPrefix1;
            m_currentSymbolNameUndecoratedWithPrefixes +=
                currentSymbolNameUndecoratedPrefix2;
            m_currentSymbolNameUndecoratedWithPrefixes +=
                m_currentSymbolNameUndecorated.get();
            currentSymbolNameUndecorated =
                m_currentSymbolNameUndecoratedWithPrefixes.c_str();
        }

        return SymbolEnum::Symbol{
            reinterpret_cast<void*>(reinterpret_cast<BYTE*>(m_moduleBase) +
                                    currentSymbolRva),
            m_currentSymbolName.get(), currentSymbolNameUndecorated};
    }
}

void SymbolEnum::InitModuleInfo(HMODULE module) {
    auto* dosHeader = (const IMAGE_DOS_HEADER*)module;
    auto* ntHeader =
        (const IMAGE_NT_HEADERS*)((const char*)dosHeader + dosHeader->e_lfanew);
    WORD magic = ntHeader->OptionalHeader.Magic;

    std::optional<std::span<const IMAGE_CHPE_RANGE_ENTRY>> chpeRanges;
    switch (magic) {
        case IMAGE_NT_OPTIONAL_HDR32_MAGIC:
            chpeRanges = GetChpeRanges<IMAGE_NT_HEADERS32,
                                       IMAGE_LOAD_CONFIG_DIRECTORY32>(
                dosHeader, (const IMAGE_NT_HEADERS32*)ntHeader);
            break;

        case IMAGE_NT_OPTIONAL_HDR64_MAGIC:
            chpeRanges = GetChpeRanges<IMAGE_NT_HEADERS64,
                                       IMAGE_LOAD_CONFIG_DIRECTORY64>(
                dosHeader, (const IMAGE_NT_HEADERS64*)ntHeader);
            break;
    }

    m_moduleInfo.magic = magic;

    // SizeOfImage is at the same offset in the 32-bit and the 64-bit optional
    // header, so it reads correctly through either one.
    static_assert(offsetof(IMAGE_OPTIONAL_HEADER32, SizeOfImage) ==
                  offsetof(IMAGE_OPTIONAL_HEADER64, SizeOfImage));
    m_moduleInfo.imageSize = ntHeader->OptionalHeader.SizeOfImage;

    if (chpeRanges) {
        m_moduleInfo.isHybrid = true;
        m_moduleInfo.chpeRanges.assign(chpeRanges->begin(), chpeRanges->end());
    } else {
        m_moduleInfo.isHybrid = false;
    }
}

wil::com_ptr<IDiaDataSource> SymbolEnum::LoadMsdia() {
    auto enginePath = StorageManager::GetInstance().GetEnginePath();
    auto msdiaPath = enginePath / L"msdia140_windhawk.dll";

    m_msdiaModule.reset(LoadLibraryEx(msdiaPath.c_str(), nullptr,
                                      LOAD_WITH_ALTERED_SEARCH_PATH));
    THROW_LAST_ERROR_IF_NULL(m_msdiaModule);

    // msdia loads symsrv.dll by using the following call:
    // LoadLibraryExW(L"SYMSRV.DLL");
    // This is problematic for the following reasons:
    // * If another file named symsrv.dll is already loaded,
    //   it will be used instead.
    // * If not, the library loading search path doesn't include our folder
    //   by default.
    // Especially due to the first point, we patch msdia in memory to use
    // the full path to our copy of symsrv.dll.
    // Also, to prevent from other msdia instances to load our version of
    // symsrv, we name it differently.

    void** msdiaLoadLibraryExWPtr = Functions::FindImportPtr(
        m_msdiaModule.get(), "kernel32.dll", "LoadLibraryExW");
    THROW_HR_IF_NULL(E_FAIL, msdiaLoadLibraryExWPtr);

    {
        auto lock = g_msdiaPatchLock.lock_exclusive();

        DWORD dwOldProtect;
        THROW_IF_WIN32_BOOL_FALSE(VirtualProtect(
            msdiaLoadLibraryExWPtr, sizeof(*msdiaLoadLibraryExWPtr),
            PAGE_READWRITE, &dwOldProtect));
        *msdiaLoadLibraryExWPtr = MsdiaLoadLibraryExWHook;
        THROW_IF_WIN32_BOOL_FALSE(VirtualProtect(
            msdiaLoadLibraryExWPtr, sizeof(*msdiaLoadLibraryExWPtr),
            dwOldProtect, &dwOldProtect));
    }

    wil::com_ptr<IDiaDataSource> diaSource;
    THROW_IF_FAILED(NoRegCoCreate(msdiaPath.c_str(), CLSID_DiaSource,
                                  IID_PPV_ARGS(&diaSource)));

    // Decrements the reference count incremented by NoRegCoCreate.
    FreeLibrary(m_msdiaModule.get());

    return diaSource;
}
