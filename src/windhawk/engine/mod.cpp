#include "stdafx.h"

#include "customization_session.h"
#include "logger.h"
#include "mod.h"
#include "mod_config_user.h"
#include "object_security.h"
#include "path_matching.h"
#include "pe_image.h"
#include "process_lists.h"
#include "session_metadata.h"
#include "session_private_namespace.h"
#include "shared_functions.h"
#include "storage_manager.h"
#include "symbol_enum.h"
#include "tool_mod_process.h"
#include "version.h"

namespace {

const PCWSTR emptySettingStringValue = L"";

class ModDebugLoggingScope {
   public:
    ModDebugLoggingScope(PCSTR funcName)
        : m_funcName(funcName),
          m_scopedThreadVerbosity(Logger::Verbosity::kVerbose) {
        if (m_funcName) {
            VERBOSE(L">>> Entering %S", m_funcName);
        }
    }

    ~ModDebugLoggingScope() {
        if (m_funcName) {
            VERBOSE(L"<<< Exiting %S", m_funcName);
        }
    }

    ModDebugLoggingScope(const ModDebugLoggingScope&) = delete;
    ModDebugLoggingScope(ModDebugLoggingScope&&) = delete;
    ModDebugLoggingScope& operator=(const ModDebugLoggingScope&) = delete;
    ModDebugLoggingScope& operator=(ModDebugLoggingScope&&) = delete;

   private:
    PCSTR m_funcName;
    Logger::ScopedThreadVerbosity m_scopedThreadVerbosity;
};

class ModDebugLoggingScopeHelper {
   public:
    ModDebugLoggingScopeHelper(bool debugLoggingEnabled, PCSTR funcName) {
        if (debugLoggingEnabled) {
            m_modDebugLoggingScope.emplace(funcName);
        }
    }

   private:
    std::optional<ModDebugLoggingScope> m_modDebugLoggingScope;
};

// Causes all events to be logged in that scope. Prints "entering" and "exiting"
// messages on start/end.
#define MOD_DEBUG_LOGGING_SCOPE() \
    ModDebugLoggingScopeHelper(m_debugLoggingEnabled, __FUNCTION__)

// Same as above, but without the "entering" and "exiting" messages.
#define MOD_DEBUG_LOGGING_SCOPE_QUIET() \
    ModDebugLoggingScopeHelper(m_debugLoggingEnabled, nullptr)

class CrossModMutex {
   public:
    CrossModMutex(PCWSTR mutexIdentifier) {
        try {
            m_mutex.reset(CreateSymbolLoadLockMutex(mutexIdentifier, FALSE));
        } catch (const std::exception& e) {
            LOG(L"%S", e.what());
        }
    }

    operator bool() const { return !!m_mutex; }

    bool Acquire(DWORD milliseconds = INFINITE) {
        m_mutexLock = m_mutex.acquire(nullptr, milliseconds);
        return !!m_mutexLock;
    }

   private:
    HANDLE CreateSymbolLoadLockMutex(PCWSTR mutexIdentifier,
                                     BOOL initialOwner) {
        DWORD dwSessionManagerProcessId =
            CustomizationSession::GetSessionManagerProcessId();

        WCHAR sessionPrivateNamespaceName
            [SessionPrivateNamespace::kPrivateNamespaceMaxLen + 1];
        SessionPrivateNamespace::MakeName(sessionPrivateNamespaceName,
                                          dwSessionManagerProcessId);

        std::wstring mutexName = sessionPrivateNamespaceName;
        mutexName += L'\\';
        mutexName += mutexIdentifier;

        // Every engine instance, including those in sandboxed target processes,
        // opens this mutex by name to wait on it and release it, so grant just
        // those rights, not full control. CreateMutexEx requests the same
        // reduced access.
        constexpr ACCESS_MASK kMutexAccess = SYNCHRONIZE | MUTEX_MODIFY_STATE;

        wil::unique_hlocal secDesc;
        THROW_IF_WIN32_BOOL_FALSE(
            Functions::BuildSharedObjectSecurityDescriptor(kMutexAccess,
                                                           &secDesc, nullptr));

        SECURITY_ATTRIBUTES secAttr{
            .nLength = sizeof(secAttr),
            .lpSecurityDescriptor = secDesc.get(),
            .bInheritHandle = FALSE,
        };

        wil::unique_mutex_nothrow mutex(CreateMutexEx(
            &secAttr, mutexName.c_str(),
            initialOwner ? CREATE_MUTEX_INITIAL_OWNER : 0, kMutexAccess));
        THROW_LAST_ERROR_IF_NULL(mutex);

        return mutex.release();
    }

    wil::unique_mutex_nothrow m_mutex;
    wil::mutex_release_scope_exit m_mutexLock;
};

bool DoesArchitectureMatchPatternPart(std::wstring_view patternPart) {
#if defined(_M_IX86)
    if (patternPart == L"x86") {
        return true;
    }
#elif defined(_M_X64)
    // For now, x86-64 matches both x64 and ARM64.
    if (patternPart == L"x86-64" || patternPart == L"amd64") {
        return true;
    }
#elif defined(_M_ARM64)
    // For now, x86-64 matches both x64 and ARM64.
    if (patternPart == L"x86-64" || patternPart == L"arm64") {
        return true;
    }
#else
#error "Unsupported architecture"
#endif

    return false;
}

bool DoesArchitectureMatchPattern(std::wstring_view pattern) {
    for (const auto& patternPart :
         Functions::SplitStringToViews(pattern, L'|')) {
        if (DoesArchitectureMatchPatternPart(patternPart)) {
            return true;
        }
    }

    return false;
}

// The scope's own tree of the mod's configuration, or of a section of it.
std::unique_ptr<PortableSettings> GetModScopeConfig(PCWSTR modName,
                                                    const ModConfigScope& scope,
                                                    PCWSTR section) {
    auto& storageManager = StorageManager::GetInstance();
    return scope.userSid ? storageManager.GetModUserConfig(
                               modName, scope.userSid->c_str(), section)
                         : storageManager.GetModConfig(modName, section);
}

// A mod's configuration as a scope sees it: what describes the installed mod
// is read from Global(), and what a user can set for themselves from
// Scopeable(), the scope's own tree.
class ModConfigTrees {
   public:
    ModConfigTrees(PCWSTR modName, const ModConfigScope& scope)
        : m_global(
              StorageManager::GetInstance().GetModConfig(modName, nullptr)) {
        if (scope.userSid) {
            m_user = GetModScopeConfig(modName, scope, nullptr);
        }
    }

    PortableSettings& Global() { return *m_global; }
    PortableSettings& Scopeable() { return m_user ? *m_user : *m_global; }

   private:
    std::unique_ptr<PortableSettings> m_global;
    std::unique_ptr<PortableSettings> m_user;
};

// Nuked holds the reason the mod catalog took the mod off every machine.
bool IsModNuked(ModConfigTrees& config) {
    return !config.Global().GetString(L"Nuked").value_or(L"").empty();
}

// A nuked mod is disabled before the scope is consulted, so no user's
// configuration can switch it back on.
bool IsModDisabled(const Mod::ResolvedConfigScope& resolvedScope,
                   ModConfigTrees& config) {
    if (IsModNuked(config)) {
        return true;
    }

    return resolvedScope.scope.userSid
               ? resolvedScope.userDisabled
               : config.Global().GetInt(L"Disabled").value_or(0) != 0;
}

bool DoesModArchitectureMatch(ModConfigTrees& config) {
    auto architecturePattern =
        config.Global().GetString(L"Architecture").value_or(L"");
    return architecturePattern.empty() ||
           DoesArchitectureMatchPattern(architecturePattern);
}

// The mod's process patterns, read once for matching several process names
// against them.
struct ModProcessPatterns {
    bool patternsMatchCriticalSystemProcesses;
    bool includeExcludeCustomOnly;
    std::wstring include;
    std::wstring includeCustom;
    std::wstring exclude;
    std::wstring excludeCustom;
};

// The lists the mod's metadata gives come from the installed mod, the custom
// ones and their switches from the scope.
ModProcessPatterns ReadModProcessPatterns(ModConfigTrees& config) {
    auto& global = config.Global();
    auto& scopeable = config.Scopeable();
    return {
        .patternsMatchCriticalSystemProcesses =
            scopeable.GetInt(L"PatternsMatchCriticalSystemProcesses")
                .value_or(0) != 0,
        .includeExcludeCustomOnly =
            scopeable.GetInt(L"IncludeExcludeCustomOnly").value_or(0) != 0,
        .include = global.GetString(L"Include").value_or(L""),
        .includeCustom = scopeable.GetString(L"IncludeCustom").value_or(L""),
        .exclude = global.GetString(L"Exclude").value_or(L""),
        .excludeCustom = scopeable.GetString(L"ExcludeCustom").value_or(L""),
    };
}

// Whether the mod's process patterns match the given process.
// explicitIncludeOnly drops the wildcards from the include lists, so that only
// a mod which names the process outright matches. The exclude lists keep
// theirs: an exclusion which covers the process is one however it was written.
bool DoModPatternsMatchProcess(const ModProcessPatterns& patterns,
                               std::wstring_view processPath,
                               bool explicitIncludeOnly = false) {
    bool matchPatternExplicitOnly =
        explicitIncludeOnly ||
        (!patterns.patternsMatchCriticalSystemProcesses &&
         (Functions::DoesPathMatchPattern(processPath,
                                          ProcessLists::kCriticalProcesses) ||
          Functions::DoesPathMatchPattern(
              processPath, ProcessLists::kCriticalProcessesForMods)));

    bool include =
        (!patterns.includeExcludeCustomOnly &&
         Functions::DoesPathMatchPattern(processPath, patterns.include,
                                         matchPatternExplicitOnly)) ||
        Functions::DoesPathMatchPattern(processPath, patterns.includeCustom,
                                        matchPatternExplicitOnly);

    if (!include) {
        return false;
    }

    bool exclude =
        (!patterns.includeExcludeCustomOnly &&
         Functions::DoesPathMatchPattern(processPath, patterns.exclude)) ||
        Functions::DoesPathMatchPattern(processPath, patterns.excludeCustom);

    return !exclude;
}

// Whether the mod's include patterns take every process, which is a lone "*"
// among them. A wildcard which still ends in a process name asks for that
// program in particular, however wide it reaches.
bool DoModPatternsIncludeEveryProcess(const ModProcessPatterns& patterns) {
    auto listTakesEveryProcess = [](std::wstring_view patternList) {
        for (const auto& patternPart :
             Functions::SplitStringToViews(patternList, L'|')) {
            if (patternPart == L"*") {
                return true;
            }
        }

        return false;
    };

    return (!patterns.includeExcludeCustomOnly &&
            listTakesEveryProcess(patterns.include)) ||
           listTakesEveryProcess(patterns.includeCustom);
}

// The library named by the mod's settings. It must be a file in the mods
// folder, so only a bare file name is accepted: a separator, a root name or a
// ".." would make the joined path escape the folder. A ':' is rejected on its
// own, since a root name is a single drive letter and "foo:bar", a stream on
// the folder, is its own filename().
std::filesystem::path GetModLibraryPath(std::wstring_view libraryFileName) {
    if (libraryFileName.empty()) {
        throw std::runtime_error("Missing LibraryFileName value");
    }

    std::filesystem::path fileName(libraryFileName);
    if (fileName != fileName.filename() ||
        libraryFileName.find(L':') != libraryFileName.npos ||
        libraryFileName == L"." || libraryFileName == L"..") {
        throw std::runtime_error("Invalid LibraryFileName value");
    }

    return StorageManager::GetInstance().GetModsPath() / fileName;
}

Mod::ChangeMarker MakeChangeMarker(ModConfigTrees& config) {
    return {
        .libraryFileName =
            config.Global().GetString(L"LibraryFileName").value_or(L""),
        .settingsChangeTime =
            config.Scopeable().GetInt(L"SettingsChangeTime").value_or(0),
    };
}

// Whether the mod's library carries the tool mod marker in its export table.
bool DoesModExportToolModMarker(PCWSTR modName, PortableSettings& settings) {
    // A library which can't be read isn't turned into a tool mod; the load path
    // is what reports such a failure to the user.
    try {
        return ToolModProcess::DoesLibraryExportToolModMarker(GetModLibraryPath(
            settings.GetString(L"LibraryFileName").value_or(L"")));
    } catch (const std::exception& e) {
        LOG(L"Mod (%s) reading the library's exports failed: %S", modName,
            e.what());
        return false;
    }
}

// What a mod's include patterns name among the processes a tool mod's host can
// be.
struct NamedHosts {
    // The levels named, as a bitmask of HostLevelBit values: a host named by
    // its own file name is that host's level, windhawk.exe is the normal one.
    unsigned int levels = 0;

    // Whether a host was named by its own file name, which a mod naming only
    // windhawk.exe hasn't done.
    bool byHostFileName = false;

    // Whether windhawk.exe is named, which is what a legacy tool mod names.
    bool app = false;
};

NamedHosts GetNamedHosts(const ModProcessPatterns& patterns) {
    auto namesProcess = [&patterns](PCWSTR processFileName) {
        return DoModPatternsMatchProcess(patterns, processFileName,
                                         /*explicitIncludeOnly=*/true);
    };

    NamedHosts named;

    for (const auto& host : ToolModProcess::kHosts) {
        if (namesProcess(host.fileName)) {
            named.levels |= ToolModProcess::HostLevelBit(host.level);
            named.byHostFileName = true;
        }
    }

    named.app = namesProcess(ToolModProcess::kAppFileName);
    if (named.app) {
        named.levels |=
            ToolModProcess::HostLevelBit(ToolModProcess::HostLevel::kNormal);
    }

    return named;
}

// The levels the hosted mod named when this host was launched for it, recorded
// by the first load decision, which runs before the mod is loaded.
unsigned int RecordHostedModLevelsAtLaunch(unsigned int namedLevels) {
    // No set of levels has every bit set, which leaves a value to stand for
    // "nothing recorded yet".
    constexpr unsigned int kUnrecorded = ~0u;

    static constinit std::atomic<unsigned int> levelsAtLaunch{kUnrecorded};

    unsigned int recorded = kUnrecorded;
    if (levelsAtLaunch.compare_exchange_strong(recorded, namedLevels)) {
        return namedLevels;
    }

    return recorded;
}

// What the mod's settings say it asks for as a tool mod, or nothing when it
// isn't one: its includes name a windhawk-mod*.exe host outright, or
// windhawk.exe outright with the tool mod marker in its export table. The
// answer doesn't depend on the process asking, so a mod is never handed a host
// it then refuses to load in. changeMarker, when given, is filled in for a tool
// mod.
std::optional<ToolModProcess::ToolModInfo> GetToolModInfo(
    PCWSTR modName,
    ModConfigTrees& config,
    Mod::ChangeMarker* changeMarker = nullptr) {
    auto named = GetNamedHosts(ReadModProcessPatterns(config));

    ToolModProcess::ToolModInfo info;

    if (named.byHostFileName) {
        // A host named by its own file name needs no marker. windhawk.exe, if
        // named too, is the normal level.
        info.requestedLevels = named.levels;
    } else if (named.app &&
               DoesModExportToolModMarker(modName, config.Global())) {
        // windhawk.exe and the marker, with no host named: the normal level.
        info.requestedLevels = named.levels;
    } else {
        return std::nullopt;
    }

    // A mod which reads -tool-mod names windhawk.exe, to stay hosted by a
    // Windhawk which knows no other host.
    info.legacy = named.app;

    if (changeMarker) {
        *changeMarker = MakeChangeMarker(config);
    }

    return info;
}

// Temporary compatibility code.
bool ShouldUseCompatDemangling(wil::zwstring_view modName,
                               std::wstring_view modVersion) {
    struct {
        std::wstring_view modNamePrefix;
        std::vector<std::wstring_view> versions;
    } compatMods[] = {
        {L"start-menu-all-apps", {L"1.0", L"1.0.1"}},
        {L"taskbar-button-click", {L"1.0", L"1.0.1"}},
        {L"taskbar-clock-customization",
         {L"1.0", L"1.0.1", L"1.0.2", L"1.0.3", L"1.0.4", L"1.0.5"}},
        {L"taskbar-grouping", {L"1.0"}},
        {L"taskbar-icon-size", {L"1.0", L"1.0.1", L"1.0.2"}},
        {L"taskbar-labels", {L"1.0", L"1.0.1", L"1.0.2", L"1.0.3"}},
        {L"taskbar-thumbnail-reorder", {L"1.0", L"1.0.1", L"1.0.2"}},
    };

    for (const auto& compatMod : compatMods) {
        if (modName == compatMod.modNamePrefix ||
            (modName.starts_with(L"local@") &&
             modName.substr(6).starts_with(compatMod.modNamePrefix))) {
            if (modVersion == L"-") {
                return true;
            }

            for (const auto& compatModVersion : compatMod.versions) {
                if (modVersion == compatModVersion) {
                    return true;
                }
            }

            return false;
        }
    }

    return false;
}

bool IsModBanned(wil::zwstring_view modName, std::wstring_view modVersion) {
    bool banned = false;

#if defined(_M_IX86)
    constexpr std::wstring_view kX86 =
        L"Not loading an incompatible mod: "
        L"https://github.com/ramensoftware/windhawk-mods/issues/1878";

    struct {
        std::wstring_view modName;
        std::vector<std::wstring_view> versions;
        std::wstring_view reason;
    } incompatibleMods[] = {
        // Incompatible with 32-bit programs, caused by a missing calling
        // convention.
        // https://github.com/ramensoftware/windhawk-mods/issues/1878
        {L"no-hidden-cursor", {L"1.0.0"}, kX86},
        {L"no-focus-rectangle", {L"1.0.0", L"1.0.1", L"1.0.2"}, kX86},
        {L"disable-office-hotkeys", {L"1.0.0"}, kX86},
        {L"disable-feedback-hub-hotkey", {L"1.0.0"}, kX86},
    };

    std::wstring_view reason;

    for (const auto& incompatibleMod : incompatibleMods) {
        if (modName == incompatibleMod.modName) {
            if (modVersion == L"-") {
                banned = true;
                reason = incompatibleMod.reason;
                break;
            }

            for (const auto& compatModVersion : incompatibleMod.versions) {
                if (modVersion == compatModVersion) {
                    banned = true;
                    reason = incompatibleMod.reason;
                    break;
                }
            }

            break;
        }
    }

    if (banned && !reason.empty()) {
        LOG(L"%.*s", wil::safe_cast<int>(reason.length()), reason.data());
    }
#endif  // defined(_M_IX86)

    return banned;
}

wil::unique_hmodule SetModShimsLibraryIfNeeded(HMODULE mod) {
    constexpr WCHAR kShimLibraryFileName[] = L"windhawk-mod-shim.dll";
    wil::unique_hmodule shimModule;

    auto patchFunction = [](void* patchTarget, void* newCallTarget) {
#if defined(_M_X64)
#pragma pack(push, 1)
        // 64-bit indirect absolute jump.
        typedef struct _JMP_ABS {
            UINT8 opcode0;  // FF25 00000000: JMP [+6]
            UINT8 opcode1;
            UINT32 dummy;
            UINT64 address;  // Absolute destination address
        } JMP_ABS, *PJMP_ABS;
#pragma pack(pop)

        JMP_ABS* pJmp = (JMP_ABS*)patchTarget;

        DWORD dwOldProtect;
        THROW_IF_WIN32_BOOL_FALSE(VirtualProtect(
            pJmp, sizeof(*pJmp), PAGE_EXECUTE_READWRITE, &dwOldProtect));

        pJmp->opcode0 = 0xFF;
        pJmp->opcode1 = 0x25;
        pJmp->dummy = 0x00000000;
        pJmp->address = (UINT64)newCallTarget;

        THROW_IF_WIN32_BOOL_FALSE(
            VirtualProtect(pJmp, sizeof(*pJmp), dwOldProtect, &dwOldProtect));
#elif defined(_M_IX86)
#pragma pack(push, 1)
        // 32-bit direct relative jump/call.
        typedef struct _JMP_REL {
            UINT8 opcode;    // E9/E8 xxxxxxxx: JMP/CALL +5+xxxxxxxx
            UINT32 operand;  // Relative destination address
        } JMP_REL, *PJMP_REL, CALL_REL;
#pragma pack(pop)

        JMP_REL* pJmp = (JMP_REL*)patchTarget;

        DWORD dwOldProtect;
        THROW_IF_WIN32_BOOL_FALSE(VirtualProtect(
            pJmp, sizeof(*pJmp), PAGE_EXECUTE_READWRITE, &dwOldProtect));

        pJmp->opcode = 0xE9;
        pJmp->operand = (UINT32)((BYTE*)newCallTarget -
                                 ((BYTE*)patchTarget + sizeof(JMP_REL)));

        THROW_IF_WIN32_BOOL_FALSE(
            VirtualProtect(pJmp, sizeof(*pJmp), dwOldProtect, &dwOldProtect));
#elif defined(_M_ARM64)
#pragma pack(push, 1)
        // 64-bit indirect absolute jump.
        typedef struct _JMP_ABS {
            UINT32 cmd1;     // ldr x9, +8
            UINT32 cmd2;     // br x9
            UINT64 address;  // Absolute destination address
        } JMP_ABS, *PJMP_ABS;
#pragma pack(pop)

        JMP_ABS* pJmp = (JMP_ABS*)patchTarget;

        DWORD dwOldProtect;
        THROW_IF_WIN32_BOOL_FALSE(VirtualProtect(
            pJmp, sizeof(*pJmp), PAGE_EXECUTE_READWRITE, &dwOldProtect));

        pJmp->cmd1 = 0x58000049;  // ldr x9, +8
        pJmp->cmd2 = 0xd61f0120;  // br x9
        pJmp->address = (UINT64)newCallTarget;

        THROW_IF_WIN32_BOOL_FALSE(
            VirtualProtect(pJmp, sizeof(*pJmp), dwOldProtect, &dwOldProtect));

        FlushInstructionCache(GetCurrentProcess(), pJmp, sizeof(*pJmp));
#else
#error "Unsupported architecture"
#endif
    };

#if defined(_M_X64) || defined(_M_ARM64)
    // WindhawkUtils::HookSymbols(
    //     HINSTANCE__*, WindhawkUtils::SYMBOL_HOOK const*, unsigned long long)
    auto* hookSymbolsOld1 = GetProcAddress(
        mod,
        R"(_ZN13WindhawkUtils11HookSymbolsEP11HINSTANCE__PKNS_11SYMBOL_HOOKEy)");

    // WindhawkUtils::HookSymbols(
    //     HINSTANCE__*, WindhawkUtils::SYMBOL_HOOK const*, unsigned long long,
    //     tagWH_FIND_SYMBOL_OPTIONS const*)
    auto* hookSymbolsOld2 = GetProcAddress(
        mod,
        R"(_ZN13WindhawkUtils11HookSymbolsEP11HINSTANCE__PKNS_11SYMBOL_HOOKEyPK25tagWH_FIND_SYMBOL_OPTIONS)");

    // HookSymbols(HINSTANCE__*, SYMBOL_HOOK const*, unsigned long long)
    auto* localHookSymbols =
        GetProcAddress(mod, R"(_Z11HookSymbolsP11HINSTANCE__PK11SYMBOL_HOOKy)");

    // HookSymbolsWithOnlineCacheFallback(
    //     HINSTANCE__*, SYMBOL_HOOK const*, unsigned long long)
    auto* localHookSymbolsWithOnlineCacheFallback = GetProcAddress(
        mod,
        R"(_Z34HookSymbolsWithOnlineCacheFallbackP11HINSTANCE__PK11SYMBOL_HOOKy)");

    // CmwfHookSymbols(
    //     HINSTANCE__*, CMWF_SYMBOL_HOOK const*, unsigned long long)
    auto* localCmwfHookSymbols = GetProcAddress(
        mod, R"(_Z15CmwfHookSymbolsP11HINSTANCE__PK16CMWF_SYMBOL_HOOKy)");

    if (!hookSymbolsOld1 && !hookSymbolsOld2 && !localHookSymbols &&
        !localHookSymbolsWithOnlineCacheFallback && !localCmwfHookSymbols) {
        return nullptr;
    }

    auto& storageManager = StorageManager::GetInstance();

    auto libraryPath = storageManager.GetModsPath() / kShimLibraryFileName;

    shimModule.reset(LoadLibraryEx(libraryPath.c_str(), nullptr,
                                   LOAD_WITH_ALTERED_SEARCH_PATH));
    if (!shimModule) {
        return nullptr;
    }

    if (hookSymbolsOld1 || localHookSymbols ||
        localHookSymbolsWithOnlineCacheFallback) {
        void* newCallTarget = GetProcAddress(
            shimModule.get(),
            R"(_ZN13WindhawkUtils11HookSymbolsEP11HINSTANCE__PKNS_17SYMBOL_HOOK_OLD_1Ey)");
        if (newCallTarget) {
            if (hookSymbolsOld1) {
                patchFunction(hookSymbolsOld1, newCallTarget);
            }

            if (localHookSymbols) {
                patchFunction(localHookSymbols, newCallTarget);
            }

            if (localHookSymbolsWithOnlineCacheFallback) {
                patchFunction(localHookSymbolsWithOnlineCacheFallback,
                              newCallTarget);
            }
        }
    }

    if (hookSymbolsOld2) {
        void* newCallTarget = GetProcAddress(
            shimModule.get(),
            R"(_ZN13WindhawkUtils11HookSymbolsEP11HINSTANCE__PKNS_17SYMBOL_HOOK_OLD_2EyPKNS_29tagWH_FIND_SYMBOL_OPTIONS_OLDE)");
        if (newCallTarget) {
            patchFunction(hookSymbolsOld2, newCallTarget);
        }
    }

    if (localCmwfHookSymbols) {
        void* newCallTarget = GetProcAddress(
            shimModule.get(),
            R"(_Z15CmwfHookSymbolsP11HINSTANCE__PK16CMWF_SYMBOL_HOOKy)");
        if (newCallTarget) {
            patchFunction(localCmwfHookSymbols, newCallTarget);
        }
    }
#elif defined(_M_IX86)
    // WindhawkUtils::HookSymbols(
    //     HINSTANCE__*, WindhawkUtils::SYMBOL_HOOK const*, unsigned int)
    auto* hookSymbolsOld1 = GetProcAddress(
        mod,
        R"(_ZN13WindhawkUtils11HookSymbolsEP11HINSTANCE__PKNS_11SYMBOL_HOOKEj)");

    // WindhawkUtils::HookSymbols(
    //     HINSTANCE__*, WindhawkUtils::SYMBOL_HOOK const*, unsigned int,
    //     tagWH_FIND_SYMBOL_OPTIONS const*)
    auto* hookSymbolsOld2 = GetProcAddress(
        mod,
        R"(_ZN13WindhawkUtils11HookSymbolsEP11HINSTANCE__PKNS_11SYMBOL_HOOKEjPK25tagWH_FIND_SYMBOL_OPTIONS)");

    // HookSymbols(HINSTANCE__*, SYMBOL_HOOK const*, unsigned int)
    auto* localHookSymbols =
        GetProcAddress(mod, R"(_Z11HookSymbolsP11HINSTANCE__PK11SYMBOL_HOOKj)");

    // CmwfHookSymbols(
    //     HINSTANCE__*, CMWF_SYMBOL_HOOK const*, unsigned int)
    auto* localCmwfHookSymbols = GetProcAddress(
        mod, R"(_Z15CmwfHookSymbolsP11HINSTANCE__PK16CMWF_SYMBOL_HOOKj)");

    if (!hookSymbolsOld1 && !hookSymbolsOld2 && !localHookSymbols &&
        !localCmwfHookSymbols) {
        return nullptr;
    }

    auto& storageManager = StorageManager::GetInstance();

    auto libraryPath = storageManager.GetModsPath() / kShimLibraryFileName;

    shimModule.reset(LoadLibraryEx(libraryPath.c_str(), nullptr,
                                   LOAD_WITH_ALTERED_SEARCH_PATH));
    if (!shimModule) {
        return nullptr;
    }

    if (hookSymbolsOld1 || localHookSymbols) {
        void* newCallTarget = GetProcAddress(
            shimModule.get(),
            R"(_ZN13WindhawkUtils11HookSymbolsEP11HINSTANCE__PKNS_17SYMBOL_HOOK_OLD_1Ej)");
        if (newCallTarget) {
            if (hookSymbolsOld1) {
                patchFunction(hookSymbolsOld1, newCallTarget);
            }

            if (localHookSymbols) {
                patchFunction(localHookSymbols, newCallTarget);
            }
        }
    }

    if (hookSymbolsOld2) {
        void* newCallTarget = GetProcAddress(
            shimModule.get(),
            R"(_ZN13WindhawkUtils11HookSymbolsEP11HINSTANCE__PKNS_17SYMBOL_HOOK_OLD_2EjPKNS_29tagWH_FIND_SYMBOL_OPTIONS_OLDE)");
        if (newCallTarget) {
            patchFunction(hookSymbolsOld2, newCallTarget);
        }
    }

    if (localCmwfHookSymbols) {
        void* newCallTarget = GetProcAddress(
            shimModule.get(),
            R"(_Z15CmwfHookSymbolsP11HINSTANCE__PK16CMWF_SYMBOL_HOOKj)");
        if (newCallTarget) {
            patchFunction(localCmwfHookSymbols, newCallTarget);
        }
    }
#else
#error "Unsupported architecture"
#endif

    return shimModule;
}

// The local storage name prefix under which the options of a `$dynamicSelect`
// setting are stored: `::wh_select_option::<setting path>::<option value>`,
// with the option label as the string value.
constexpr WCHAR kDynamicSelectOptionPrefix[] = L"::wh_select_option::";

// A setting's declaration path: dot-separated segments of `[0-9A-Za-z_-]`, the
// settings key charset without array subscripts.
bool IsValidDynamicSelectSettingPath(PCWSTR settingPath) {
    bool segmentEmpty = true;
    for (PCWSTR p = settingPath; *p; p++) {
        WCHAR c = *p;
        if (c == L'.') {
            if (segmentEmpty) {
                return false;
            }
            segmentEmpty = true;
        } else if ((c >= L'0' && c <= L'9') || (c >= L'A' && c <= L'Z') ||
                   (c >= L'a' && c <= L'z') || c == L'_' || c == L'-') {
            segmentEmpty = false;
        } else {
            return false;
        }
    }

    return !segmentEmpty;
}

std::wstring DynamicSelectOptionsNamePrefix(PCWSTR settingPath) {
    std::wstring prefix = kDynamicSelectOptionPrefix;
    prefix += settingPath;
    prefix += L"::";
    return prefix;
}

// Checks whether the module is CHPE, ARM64EC or ARM64X.
bool IsHybridModule(const IMAGE_DOS_HEADER* dosHeader,
                    const IMAGE_NT_HEADERS* ntHeader) {
    auto* opt = &ntHeader->OptionalHeader;

    if (opt->NumberOfRvaAndSizes <= IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG ||
        !opt->DataDirectory[IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG].VirtualAddress) {
        return false;
    }

    DWORD loadConfigRva =
        opt->DataDirectory[IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG].VirtualAddress;
    DWORD directorySize =
        opt->DataDirectory[IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG].Size;

    constexpr DWORD kMinSize =
        offsetof(IMAGE_LOAD_CONFIG_DIRECTORY, CHPEMetadataPointer) +
        sizeof(IMAGE_LOAD_CONFIG_DIRECTORY::CHPEMetadataPointer);

    if (directorySize < kMinSize || loadConfigRva >= opt->SizeOfImage ||
        opt->SizeOfImage - loadConfigRva < kMinSize) {
        return false;
    }

    auto* cfg =
        (const IMAGE_LOAD_CONFIG_DIRECTORY*)((const char*)dosHeader +
                                             loadConfigRva);

    if (cfg->Size < kMinSize) {
        return false;
    }

    return cfg->CHPEMetadataPointer != 0;
}

bool IsRvaInExecutableSection(HMODULE module, ULONG_PTR rva) {
    if (rva == 0 || !module) {
        return false;
    }

    const auto* dos = reinterpret_cast<const IMAGE_DOS_HEADER*>(module);
    if (dos->e_magic != IMAGE_DOS_SIGNATURE) {
        return false;
    }

    const auto* nt = reinterpret_cast<const IMAGE_NT_HEADERS*>(
        reinterpret_cast<const BYTE*>(module) + dos->e_lfanew);
    if (nt->Signature != IMAGE_NT_SIGNATURE) {
        return false;
    }

    const auto* sec = IMAGE_FIRST_SECTION(nt);
    for (WORD i = 0; i < nt->FileHeader.NumberOfSections; ++i, ++sec) {
        if ((sec->Characteristics & IMAGE_SCN_MEM_EXECUTE) == 0) {
            continue;
        }
        const DWORD size = sec->Misc.VirtualSize ? sec->Misc.VirtualSize
                                                 : sec->SizeOfRawData;
        if (rva >= sec->VirtualAddress &&
            rva < static_cast<ULONG_PTR>(sec->VirtualAddress) + size) {
            return true;
        }
    }

    return false;
}

DWORD GetModuleHeadersSize(HMODULE module) {
    if (!module) {
        return 0;
    }
    const auto* dos = reinterpret_cast<const IMAGE_DOS_HEADER*>(module);
    if (dos->e_magic != IMAGE_DOS_SIGNATURE) {
        return 0;
    }
    const auto* nt = reinterpret_cast<const IMAGE_NT_HEADERS*>(
        reinterpret_cast<const BYTE*>(module) + dos->e_lfanew);
    if (nt->Signature != IMAGE_NT_SIGNATURE) {
        return 0;
    }
    return nt->OptionalHeader.SizeOfHeaders;
}

class HookSymbolsSession {
   public:
    HookSymbolsSession(LoadedMod* loadedMod,
                       HMODULE module,
                       const WH_SYMBOL_HOOK* symbolHooks,
                       size_t symbolHooksCount)
        : m_loadedMod(loadedMod), m_module(module) {
        CalculateHookSymbolsInitialParams();

        std::transform(symbolHooks, symbolHooks + symbolHooksCount,
                       std::back_inserter(m_symbolHooksUnresolved),
                       [](auto& elem) { return &elem; });
    }

    bool OnSymbolResolved(std::wstring_view symbol, void* address) {
        auto it = std::find_if(
            m_symbolHooksUnresolved.begin(), m_symbolHooksUnresolved.end(),
            [&symbol](const auto* symbolHook) {
                for (size_t s = 0; s < symbolHook->symbolsCount; s++) {
                    auto hookSymbol =
                        std::wstring_view(symbolHook->symbols[s].string,
                                          symbolHook->symbols[s].length);
                    if (hookSymbol == symbol) {
                        return true;
                    }
                }
                return false;
            });
        if (it == m_symbolHooksUnresolved.end()) {
            return false;
        }

        const auto* symbolHook = *it;

        if (symbolHook->hookFunction) {
            ULONG_PTR rva = (ULONG_PTR)address - (ULONG_PTR)m_module;
            if (!IsRvaInExecutableSection(m_module, rva)) {
                LOG(L"Ignoring non-executable hook target %p (RVA 0x%Ix) for %.*s",
                    address, rva, wil::safe_cast<int>(symbol.length()),
                    symbol.data());
                return false;
            }
            m_pendingHooks.emplace_back(address, symbolHook->hookFunction,
                                        symbolHook->pOriginalFunction);
            VERBOSE(L"To be hooked %p: %.*s", address,
                    wil::safe_cast<int>(symbol.length()), symbol.data());
        } else {
            if (symbolHook->pOriginalFunction) {
                *symbolHook->pOriginalFunction = address;
            }
            VERBOSE(L"Found %p: %.*s", address,
                    wil::safe_cast<int>(symbol.length()), symbol.data());
        }

        m_newSystemCacheStr += m_cacheSep;
        m_newSystemCacheStr += symbol;
        m_newSystemCacheStr += m_cacheSep;
        m_newSystemCacheStr +=
            std::to_wstring((ULONG_PTR)address - (ULONG_PTR)m_module);

        m_symbolHooksUnresolved.erase(it);
        return true;
    }

    enum class ResolveSymbolsFromCacheResult {
        kSuccess,
        kError,
        kNoCache,
        kCachedErrorForThrottle,
    };

    ResolveSymbolsFromCacheResult ResolveSymbolsFromCache(
        std::optional<ULONGLONG> cachedErrorForThrottleMaxTime) {
        std::wstring cacheBuffer;
        try {
            auto& storageManager = StorageManager::GetInstance();
            const bool usePrivilegedTier =
                !storageManager.IsPortable() &&
                storageManager.IsCurrentProcessPrivileged();

            if (!storageManager.IsPortable()) {
                // Privileged processes ONLY read the privileged tier; standard
                // and sandboxed processes check the privileged tier first
                // (read-only) before falling back to the shared writable tier.
                auto privilegedCache = storageManager.GetModWritableConfig(
                    m_loadedMod->GetModName(), L"SymbolCache", false,
                    /*privilegedTier=*/true);
                cacheBuffer =
                    privilegedCache->GetString(m_cacheStrKey.c_str())
                        .value_or(L"");
            }

            if (cacheBuffer.empty() && !usePrivilegedTier) {
                auto symbolCache = storageManager.GetModWritableConfig(
                    m_loadedMod->GetModName(), L"SymbolCache", false,
                    /*privilegedTier=*/false);
                cacheBuffer =
                    symbolCache->GetString(m_cacheStrKey.c_str()).value_or(L"");
            }

            if (cacheBuffer.empty()) {
                return ResolveSymbolsFromCacheResult::kNoCache;
            }
        } catch (const std::exception& e) {
            LOG(L"%S", e.what());
            return ResolveSymbolsFromCacheResult::kError;
        }

        VERBOSE(L"Using symbol cache %.*s: %.*s",
                wil::safe_cast<int>(m_cacheStrKey.length()),
                m_cacheStrKey.data(), wil::safe_cast<int>(cacheBuffer.length()),
                cacheBuffer.data());

        if (cacheBuffer.starts_with(kErrorCachePrefix)) {
            auto cacheBufferWithoutPrefix =
                std::wstring_view(cacheBuffer).substr(kErrorCachePrefix.size());
            auto cacheBufferParts = Functions::SplitStringToViews(
                cacheBufferWithoutPrefix, kErrorCacheSep);
            if (cacheBufferParts.size() < 6 ||
                cacheBufferParts[0] != std::wstring_view(&kErrorCacheVer, 1)) {
                return ResolveSymbolsFromCacheResult::kNoCache;
            }

            if (cacheBufferParts[1] !=
                    std::to_wstring(
                        CustomizationSession::GetSessionManagerProcessId()) ||
                cacheBufferParts[2] !=
                    std::to_wstring(wil::filetime::to_int64(
                        CustomizationSession::
                            GetSessionManagerProcessCreationTime()))) {
                return ResolveSymbolsFromCacheResult::kNoCache;
            }

            // Don't throttle if the mod was updated or recompiled since the
            // error was cached. The new library may hook a different set of
            // symbols, so the previous failure isn't predictive. A recompile
            // keeps the version but always gets a new library file name.
            if (cacheBufferParts[4] != m_loadedMod->GetModVersion() ||
                cacheBufferParts[5] != m_loadedMod->GetLibraryFileName()) {
                return ResolveSymbolsFromCacheResult::kNoCache;
            }

            ULONGLONG errorTime = std::wcstoull(
                std::wstring(cacheBufferParts[3]).c_str(), nullptr, 10);

            ULONGLONG currentTime =
                wil::filetime::to_int64(wil::filetime::get_system_time());

            if (cachedErrorForThrottleMaxTime &&
                currentTime - errorTime <= *cachedErrorForThrottleMaxTime) {
                return ResolveSymbolsFromCacheResult::kCachedErrorForThrottle;
            }

            return ResolveSymbolsFromCacheResult::kNoCache;
        }

        if (!ResolveSymbolsFromCacheString(cacheBuffer)) {
            return ResolveSymbolsFromCacheResult::kNoCache;
        }

        return ResolveSymbolsFromCacheResult::kSuccess;
    }

    bool ResolveSymbolsFromCacheString(std::wstring_view cache) {
        auto cacheParts = Functions::SplitStringToViews(cache, m_cacheSep);
        return ResolveSymbolsFromCacheStringParts(cacheParts);
    }

    bool ResolveSymbolsFromCacheStringParts(
        std::vector<std::wstring_view>& cacheParts) {
        // In the new format, cacheParts[1] and cacheParts[2] are
        // ignored and act like comments.
        if (cacheParts.size() < 3 ||
            cacheParts[0] != std::wstring_view(&kCacheVer, 1)) {
            return false;
        }

        // The cache isn't trusted: the registry cache is world writable by
        // design, and the online cache comes from a mod-configured URL. An
        // offset outside the image (or inside the PE headers) would place a
        // hook at an address of the cache writer's choosing, so reject the
        // whole entry.
        const ULONGLONG minValidOffset = GetModuleHeadersSize(m_module);
        for (size_t i = 3; i + 1 < cacheParts.size(); i += 2) {
            const auto& address = cacheParts[i + 1];
            if (address.length() != 0) {
                ULONGLONG offset = ParseCachedOffset(address);
                if (offset == 0 || offset < minValidOffset ||
                    offset >= m_moduleImageSize) {
                    LOG(L"Ignoring symbol cache with an out of bounds offset");
                    return false;
                }
            }
        }

        for (size_t i = 3; i + 1 < cacheParts.size(); i += 2) {
            const auto& symbol = cacheParts[i];
            const auto& address = cacheParts[i + 1];
            if (address.length() == 0) {
                continue;
            }

            void* addressPtr =
                (void*)(ParseCachedOffset(address) + (ULONG_PTR)m_module);

            OnSymbolResolved(symbol, addressPtr);
        }

        std::erase_if(m_symbolHooksUnresolved, [this, &cacheParts](
                                                   const auto* symbolHook) {
            if (!symbolHook->optional) {
                return false;
            }

            size_t noAddressMatchCount = 0;
            for (size_t j = 3; j + 1 < cacheParts.size(); j += 2) {
                const auto& symbol = cacheParts[j];
                const auto& address = cacheParts[j + 1];
                if (address.length() != 0) {
                    continue;
                }

                for (size_t s = 0; s < symbolHook->symbolsCount; s++) {
                    auto hookSymbol =
                        std::wstring_view(symbolHook->symbols[s].string,
                                          symbolHook->symbols[s].length);
                    if (hookSymbol == symbol) {
                        noAddressMatchCount++;
                        break;
                    }
                }
            }

            if (noAddressMatchCount != symbolHook->symbolsCount) {
                return false;
            }

            VERBOSE(L"Optional symbol doesn't exist (from cache)");
            for (size_t s = 0; s < symbolHook->symbolsCount; s++) {
                auto hookSymbol =
                    std::wstring_view(symbolHook->symbols[s].string,
                                      symbolHook->symbols[s].length);
                VERBOSE(L"    %.*s", wil::safe_cast<int>(hookSymbol.length()),
                        hookSymbol.data());
            }

            for (size_t s = 0; s < symbolHook->symbolsCount; s++) {
                auto hookSymbol =
                    std::wstring_view(symbolHook->symbols[s].string,
                                      symbolHook->symbols[s].length);
                m_newSystemCacheStr += m_cacheSep;
                m_newSystemCacheStr += hookSymbol;
                m_newSystemCacheStr += m_cacheSep;
            }

            return true;  // Mark for removal.
        });

        return true;
    }

    bool UpdateSymbolsCache() {
        try {
            auto& storageManager = StorageManager::GetInstance();
            const bool writePrivilegedTier =
                !storageManager.IsPortable() &&
                storageManager.IsCurrentProcessPrivileged();
            auto symbolCache = storageManager.GetModWritableConfig(
                m_loadedMod->GetModName(), L"SymbolCache", true,
                writePrivilegedTier);
            symbolCache->SetString(m_cacheStrKey.c_str(),
                                   m_newSystemCacheStr.c_str());
            return true;
        } catch (const std::exception& e) {
            LOG(L"%S", e.what());
        }

        return false;
    }

    bool UpdateSymbolsCacheWithErrorForThrottle() {
        try {
            auto errorForThrottleCacheStr = std::wstring(kErrorCachePrefix);
            errorForThrottleCacheStr += kErrorCacheVer;

            errorForThrottleCacheStr += kErrorCacheSep;
            errorForThrottleCacheStr += std::to_wstring(
                CustomizationSession::GetSessionManagerProcessId());

            errorForThrottleCacheStr += kErrorCacheSep;
            errorForThrottleCacheStr += std::to_wstring(wil::filetime::to_int64(
                CustomizationSession::GetSessionManagerProcessCreationTime()));

            errorForThrottleCacheStr += kErrorCacheSep;
            errorForThrottleCacheStr += std::to_wstring(
                wil::filetime::to_int64(wil::filetime::get_system_time()));

            errorForThrottleCacheStr += kErrorCacheSep;
            errorForThrottleCacheStr += m_loadedMod->GetModVersion();

            errorForThrottleCacheStr += kErrorCacheSep;
            errorForThrottleCacheStr += m_loadedMod->GetLibraryFileName();

            errorForThrottleCacheStr += kErrorCacheSep;
            errorForThrottleCacheStr += m_moduleFileName;
            errorForThrottleCacheStr += L'-';
            errorForThrottleCacheStr += m_timeStamp;
            errorForThrottleCacheStr += L'-';
            errorForThrottleCacheStr += m_imageSize;

            auto& storageManager = StorageManager::GetInstance();
            const bool writePrivilegedTier =
                !storageManager.IsPortable() &&
                storageManager.IsCurrentProcessPrivileged();
            auto symbolCache = storageManager.GetModWritableConfig(
                m_loadedMod->GetModName(), L"SymbolCache", true,
                writePrivilegedTier);
            symbolCache->SetString(m_cacheStrKey.c_str(),
                                   errorForThrottleCacheStr.c_str());
            return true;
        } catch (const std::exception& e) {
            LOG(L"%S", e.what());
        }

        return false;
    }

    void MarkUnresolvedSymbolsAsMissing() {
        std::erase_if(m_symbolHooksUnresolved, [this](const auto* symbolHook) {
            VERBOSE(L"Unresolved symbol%s",
                    symbolHook->optional ? L" (optional)" : L"");
            for (size_t s = 0; s < symbolHook->symbolsCount; s++) {
                auto hookSymbol =
                    std::wstring_view(symbolHook->symbols[s].string,
                                      symbolHook->symbols[s].length);
                VERBOSE(L"    %.*s", wil::safe_cast<int>(hookSymbol.length()),
                        hookSymbol.data());
            }

            if (!symbolHook->optional) {
                return false;
            }

            for (size_t s = 0; s < symbolHook->symbolsCount; s++) {
                auto hookSymbol =
                    std::wstring_view(symbolHook->symbols[s].string,
                                      symbolHook->symbols[s].length);
                m_newSystemCacheStr += m_cacheSep;
                m_newSystemCacheStr += hookSymbol;
                m_newSystemCacheStr += m_cacheSep;
            }

            return true;  // Mark for removal.
        });
    }

    bool IsTargetModuleHybrid() const { return m_isHybridModule; }

    const std::wstring& GetCacheStrKey() const { return m_cacheStrKey; }

    const std::wstring& GetTargetModuleFileName() const {
        return m_moduleFileName;
    }

    bool AreAllSymbolsResolved() const {
        return m_symbolHooksUnresolved.empty();
    }

    // Sets all of the resolved hooks, and returns whether all of them were set.
    // A hook that couldn't be set is logged by SetFunctionHook, and the
    // remaining hooks are still set.
    bool ApplyPendingHooks() {
        VERBOSE(L"Applying hooks");

        bool allHooksSet = true;

        for (const auto& hook : m_pendingHooks) {
            if (!m_loadedMod->SetFunctionHook(hook.targetFunction,
                                              hook.hookFunction,
                                              hook.originalFunction)) {
                allHooksSet = false;
            }
        }

        m_pendingHooks.clear();

        return allHooksSet;
    }

   private:
    static ULONGLONG ParseCachedOffset(std::wstring_view address) {
        return std::wcstoull(std::wstring(address).c_str(), nullptr, 10);
    }

    void CalculateHookSymbolsInitialParams() {
        HMODULE module = m_module;

        std::filesystem::path modulePath =
            wil::GetModuleFileName<std::wstring>(module);
        auto moduleFileName = modulePath.filename().wstring();
        LCMapStringEx(
            LOCALE_NAME_USER_DEFAULT, LCMAP_LOWERCASE, &moduleFileName[0],
            wil::safe_cast<int>(moduleFileName.length()), &moduleFileName[0],
            wil::safe_cast<int>(moduleFileName.length()), nullptr, nullptr, 0);

        VERBOSE(L"Module: %p", module);
        VERBOSE(L"Path: %s", modulePath.c_str());
        VERBOSE(L"Version: %S", Functions::GetModuleVersion(module).c_str());

        IMAGE_DOS_HEADER* dosHeader = (IMAGE_DOS_HEADER*)module;
        IMAGE_NT_HEADERS* ntHeader =
            (IMAGE_NT_HEADERS*)((BYTE*)dosHeader + dosHeader->e_lfanew);
        auto timeStamp = std::to_wstring(ntHeader->FileHeader.TimeDateStamp);
        DWORD moduleImageSize = ntHeader->OptionalHeader.SizeOfImage;
        auto imageSize = std::to_wstring(moduleImageSize);

        bool isHybridModule = IsHybridModule(dosHeader, ntHeader);

        std::wstring cacheStrKey;

        constexpr WCHAR currentArch[] =
#if defined(_M_IX86)
            L"x86";
#elif defined(_M_X64)
            L"x86-64";
#elif defined(_M_ARM64)
            L"arm64";
#else
#error "Unsupported architecture"
#endif

        GUID pdbGuid;
        DWORD pdbAge;
        if (Functions::ModuleGetPDBInfo(module, &pdbGuid, &pdbAge)) {
            constexpr size_t kMaxPdbIdentifierLength =
                sizeof("AAAAAAAABBBBCCCCDDDDEEEEEEEEEEEE12345678") - 1;
            WCHAR pdbIdentifier[kMaxPdbIdentifierLength + 1];
            swprintf_s(pdbIdentifier,
                       L"%08X%04X%04X%02X%02X%02X%02X%02X%02X%02X%02X%x",
                       pdbGuid.Data1, pdbGuid.Data2, pdbGuid.Data3,
                       pdbGuid.Data4[0], pdbGuid.Data4[1], pdbGuid.Data4[2],
                       pdbGuid.Data4[3], pdbGuid.Data4[4], pdbGuid.Data4[5],
                       pdbGuid.Data4[6], pdbGuid.Data4[7], pdbAge);

            cacheStrKey = L"pdb_";
            cacheStrKey += pdbIdentifier;
            if (isHybridModule) {
                cacheStrKey += L"_hybrid-";
                cacheStrKey += currentArch;
            }
        } else {
            cacheStrKey = L"pe_";
            cacheStrKey += currentArch;
            cacheStrKey += L'_';
            cacheStrKey += timeStamp;
            cacheStrKey += L'_';
            cacheStrKey += imageSize;
            cacheStrKey += L'_';
            cacheStrKey += moduleFileName;
            if (isHybridModule) {
                cacheStrKey += L"_hybrid";
            }
        }

        m_isHybridModule = isHybridModule;
        m_cacheSep = isHybridModule ? L';' : L'#';
        m_moduleImageSize = moduleImageSize;
        m_moduleFileName = std::move(moduleFileName);
        m_timeStamp = std::move(timeStamp);
        m_imageSize = std::move(imageSize);
        m_cacheStrKey = std::move(cacheStrKey);

        m_newSystemCacheStr = kCacheVer;
        m_newSystemCacheStr += m_cacheSep;
        m_newSystemCacheStr += Functions::ReplaceAll(
            m_moduleFileName, std::wstring_view(&m_cacheSep, 1), L"%sep%");
        m_newSystemCacheStr += m_cacheSep;
        m_newSystemCacheStr += m_timeStamp;
        m_newSystemCacheStr += L'-';
        m_newSystemCacheStr += m_imageSize;
    }

    struct PendingHook {
        void* targetFunction;
        void* hookFunction;
        void** originalFunction;
    };

    static constexpr WCHAR kCacheVer = L'1';
    static constexpr std::wstring_view kErrorCachePrefix = L"error:"sv;
    static constexpr WCHAR kErrorCacheVer = L'3';
    static constexpr WCHAR kErrorCacheSep = L'#';

    LoadedMod* m_loadedMod;
    HMODULE m_module;
    bool m_isHybridModule;
    WCHAR m_cacheSep;
    DWORD m_moduleImageSize;
    std::wstring m_moduleFileName;
    std::wstring m_timeStamp;
    std::wstring m_imageSize;
    std::wstring m_cacheStrKey;
    std::wstring m_newSystemCacheStr;
    std::vector<const WH_SYMBOL_HOOK*> m_symbolHooksUnresolved;
    std::vector<PendingHook> m_pendingHooks;
};

std::wstring GetWindowsVersionForLogging() {
    // STATIC_INIT_ONCE names the destructor as ~T, which the compiler rejects
    // for a namespace-qualified type, so pass the type through an alias.
    using CachedVersion = std::wstring;
    STATIC_INIT_ONCE(CachedVersion, result, []() {
        ULONG majorVersion = 0;
        ULONG minorVersion = 0;
        ULONG buildNumber = 0;
        Functions::GetNtVersionNumbers(&majorVersion, &minorVersion,
                                       &buildNumber);

        WCHAR buildNumberReg[32] = L"";
        DWORD buildNumberRegSize = sizeof(buildNumberReg);
        RegGetValue(HKEY_LOCAL_MACHINE,
                    L"SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion",
                    L"CurrentBuild", RRF_RT_REG_SZ, nullptr, buildNumberReg,
                    &buildNumberRegSize);

        DWORD buildRevisionReg = 0;
        DWORD buildRevisionRegSize = sizeof(buildRevisionReg);
        RegGetValue(HKEY_LOCAL_MACHINE,
                    L"SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion", L"UBR",
                    RRF_RT_REG_DWORD, nullptr, &buildRevisionReg,
                    &buildRevisionRegSize);

        std::wstring versionString;
        versionString += std::to_wstring(majorVersion);
        versionString += L'.';
        versionString += std::to_wstring(minorVersion);
        versionString += L'.';
        versionString += std::to_wstring(buildNumber);
        versionString += L" (";
        versionString += buildNumberReg;
        versionString += L'.';
        versionString += std::to_wstring(buildRevisionReg);
        versionString += L')';

        return versionString;
    }());

    return *result;
}

}  // namespace

ModMetadataWriter::ModMetadataWriter(PCWSTR category, PCWSTR modName)
    : m_category(category), m_modName(modName) {}

ModMetadataWriter::~ModMetadataWriter() {
    // Unconditionally, since a clear that raced with an update may have left
    // the value in place. Deleting one that isn't there costs a failed lookup.
    if (m_setupState.load() == SetupState::kDone) {
        RegDeleteValue(m_key.get(), m_valueName.c_str());
    }
}

bool ModMetadataWriter::EnsureSetup() {
    switch (m_setupState.load()) {
        case SetupState::kDone:
            return true;

        case SetupState::kFailed:
            // Whatever made the attempt fail - no store, or no access to it -
            // holds for the rest of the process, and retrying costs a registry
            // lookup and a hive load per update.
            return false;

        case SetupState::kInProgress:
            // Another thread is in the lookup. Waiting for it would block a
            // mod's thread on a registry hive load, and the update it's about
            // to write carries the same state anyway.
            return false;

        case SetupState::kNotStarted:
            break;
    }

    SetupState expected = SetupState::kNotStarted;
    if (!m_setupState.compare_exchange_strong(expected,
                                              SetupState::kInProgress)) {
        return false;
    }

    // Publishing the outcome after the fields are filled, on every path out
    // including a throw, is what lets the readers of kDone skip synchronizing
    // on the fields themselves.
    bool succeeded = false;
    auto publishOutcome = wil::scope_exit([this, &succeeded] {
        m_setupState.store(succeeded ? SetupState::kDone : SetupState::kFailed);
    });

    // Resolve the session, open the category key, and capture the immutable
    // per-process fields.
    std::wstring sessionId = SessionMetadata::MakeSessionId(
        CustomizationSession::GetSessionManagerProcessId(),
        wil::filetime::to_int64(
            CustomizationSession::GetSessionManagerProcessCreationTime()));
    wil::unique_hkey key;
    THROW_IF_WIN32_ERROR(SessionMetadata::OpenStoreCategoryKey(
        sessionId, m_category, KEY_SET_VALUE, key));

    m_valueName =
        SessionMetadata::MakeValueName(GetCurrentProcessId(), m_modName);

    std::filesystem::path imagePath =
        wil::QueryFullProcessImageName<std::wstring>(GetCurrentProcess());
    m_processImageName = imagePath.filename().native();

    FILETIME creationTime;
    FILETIME exitTime;
    FILETIME kernelTime;
    FILETIME userTime;
    THROW_IF_WIN32_BOOL_FALSE(GetProcessTimes(
        GetCurrentProcess(), &creationTime, &exitTime, &kernelTime, &userTime));
    m_processCreationTime = wil::filetime::to_int64(creationTime);

    m_key = std::move(key);

    succeeded = true;
    return true;
}

void ModMetadataWriter::Set(PCWSTR value) {
    if (!value) {
        if (m_setupState.load() == SetupState::kDone) {
            RegDeleteValue(m_key.get(), m_valueName.c_str());
            m_entryCreationTime.store(0);
        }
        return;
    }

    if (!EnsureSetup()) {
        return;
    }

    // Threads that find the entry unstamped race to stamp it, and all of them
    // go on to use the one stamp that lands.
    ULONGLONG entryCreationTime = m_entryCreationTime.load();
    if (entryCreationTime == 0) {
        FILETIME now;
        GetSystemTimeAsFileTime(&now);
        ULONGLONG stamp = wil::filetime::to_int64(now);

        ULONGLONG expected = 0;
        entryCreationTime =
            m_entryCreationTime.compare_exchange_strong(expected, stamp)
                ? stamp
                : expected;
    }

    std::wstring data = SessionMetadata::FormatValueData(
        entryCreationTime, m_processCreationTime, m_processImageName, value);

    THROW_IF_WIN32_ERROR(RegSetValueEx(
        m_key.get(), m_valueName.c_str(), 0, REG_SZ,
        reinterpret_cast<const BYTE*>(data.c_str()),
        wil::safe_cast<DWORD>((data.length() + 1) * sizeof(WCHAR))));
}

LoadedMod::LoadedMod(PCWSTR modName,
                     PCWSTR modVersion,
                     PCWSTR libraryFileName,
                     ModConfigScope configScope,
                     bool loadedOnStartup,
                     bool loggingEnabled,
                     bool debugLoggingEnabled)
    : m_modName(modName),
      m_modVersion(modVersion),
      m_libraryFileName(libraryFileName),
      m_configScope(std::move(configScope)),
      m_modTaskWriter(SessionMetadata::kCategoryModTask, modName),
      m_loadedOnStartup(loadedOnStartup),
      m_loggingEnabled(loggingEnabled),
      m_debugLoggingEnabled(debugLoggingEnabled),
      m_compatDemangling(ShouldUseCompatDemangling(m_modName, m_modVersion)) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    VERBOSE(L"Windows %s", GetWindowsVersionForLogging().c_str());
#if defined(_M_IX86)
#define WINDHAWK_ARCH L"x86"
#elif defined(_M_X64)
#define WINDHAWK_ARCH L"x86-64"
#elif defined(_M_ARM64)
#define WINDHAWK_ARCH L"ARM64"
#else
#error "Unsupported architecture"
#endif
    VERBOSE(L"Windhawk v" VER_FILE_VERSION_WSTR L" " WINDHAWK_ARCH L"%s",
            StorageManager::GetInstance().IsPortable() ? L" (portable)" : L"");
#undef WINDHAWK_ARCH
    VERBOSE(L"Mod id: %s", m_modName.c_str());
    VERBOSE(L"Mod version: %s", m_modVersion.c_str());
    if (m_configScope.userSid) {
        VERBOSE(L"Using the configuration of user %s",
                m_configScope.userSid->c_str());
    } else {
        VERBOSE(L"Using the global configuration");
    }

    auto libraryPath = GetModLibraryPath(m_libraryFileName);

    m_modModule.reset(LoadLibraryEx(libraryPath.c_str(), nullptr,
                                    LOAD_WITH_ALTERED_SEARCH_PATH));
    if (!m_modModule) {
        DWORD lastError = GetLastError();
        LOG(L"Mod %s: Failed to load mod module (error %lu) from path: %s",
            m_modName.c_str(), lastError, libraryPath.c_str());
        THROW_WIN32(lastError);
    }

    VERBOSE(L"Mod base address: %p", m_modModule.get());

    LoadedMod** pModPtr = reinterpret_cast<LoadedMod**>(
        GetProcAddress(m_modModule.get(), "InternalWhModPtr"));
    if (pModPtr) {
        *pModPtr = this;
    } else {
        LOG(L"Mod %s: InternalWhModPtr not found", m_modName.c_str());
    }

    try {
        m_modShimLibrary = SetModShimsLibraryIfNeeded(m_modModule.get());
    } catch (const std::exception& e) {
        LOG(L"Mod %s: %S", m_modName.c_str(), e.what());
    }
}

LoadedMod::~LoadedMod() {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

#ifdef WH_HOOKING_ENGINE_MINHOOK
    MH_STATUS status =
        MH_RemoveHookEx(reinterpret_cast<ULONG_PTR>(this), MH_ALL_HOOKS);
    if (status != MH_OK) {
        LOG(L"Mod %s error: MH_RemoveHookEx returned %d", m_modName.c_str(),
            status);
    }
#elif WH_HOOKING_ENGINE == WH_HOOKING_ENGINE_NONE
// For testing without a hooking engine.
#else
#error "Unsupported hooking engine"
#endif  // WH_HOOKING_ENGINE
}

bool LoadedMod::Initialize() {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    if (m_initialized) {
        throw std::logic_error("Already initialized");
    }

    SetTask(L"Initializing...");

    using WH_MOD_INIT_T = BOOL(__cdecl*)();
    auto pWH_ModInit = reinterpret_cast<WH_MOD_INIT_T>(
        GetProcAddress(m_modModule.get(), "_Z10Wh_ModInitv"));
    if (pWH_ModInit) {
        ToolModProcess::LegacyModInstanceCheckPatch instanceCheckPatch(
            m_modModule.get(), m_modName.c_str());
        m_initialized = pWH_ModInit();
    } else {
        m_initialized = true;
    }

    SetTask(nullptr);

    return m_initialized;
}

void LoadedMod::AfterInit() {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    using WH_MOD_AFTER_INIT_T = void(__cdecl*)();
    auto pWH_ModAfterInit = reinterpret_cast<WH_MOD_AFTER_INIT_T>(
        GetProcAddress(m_modModule.get(), "_Z15Wh_ModAfterInitv"));
    if (pWH_ModAfterInit) {
        pWH_ModAfterInit();
    }
}

void LoadedMod::BeforeUninit() {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    SetTask(L"Uninitializing...");

    using WH_MOD_BEFORE_UNINIT_T = void(__cdecl*)();
    auto pWH_ModBeforeUninit = reinterpret_cast<WH_MOD_BEFORE_UNINIT_T>(
        GetProcAddress(m_modModule.get(), "_Z18Wh_ModBeforeUninitv"));
    if (pWH_ModBeforeUninit) {
        pWH_ModBeforeUninit();
    }

    // Waits for in-flight hook creations, then locks out new ones.
    auto lock = m_hookOperationsLock.lock_exclusive();

    m_uninitializing = true;

#ifdef WH_HOOKING_ENGINE_MINHOOK
    MH_STATUS status =
        MH_QueueDisableHookEx(reinterpret_cast<ULONG_PTR>(this), MH_ALL_HOOKS);
    if (status != MH_OK) {
        LOG(L"Mod %s error: MH_QueueDisableHookEx returned %d",
            m_modName.c_str(), status);
    }
#elif WH_HOOKING_ENGINE == WH_HOOKING_ENGINE_NONE
// For testing without a hooking engine.
#else
#error "Unsupported hooking engine"
#endif  // WH_HOOKING_ENGINE
}

void LoadedMod::Uninitialize() {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    using WH_MOD_UNINIT_T = void(__cdecl*)();
    auto pWH_ModUninit = reinterpret_cast<WH_MOD_UNINIT_T>(
        GetProcAddress(m_modModule.get(), "_Z12Wh_ModUninitv"));
    if (pWH_ModUninit) {
        pWH_ModUninit();
    }
}

void LoadedMod::EnableLogging(bool enable) {
    m_loggingEnabled = enable;
}

void LoadedMod::EnableDebugLogging(bool enable) {
    m_debugLoggingEnabled = enable;
}

bool LoadedMod::SettingsChanged(bool* reload) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    *reload = false;

    using WH_MOD_SETTINGS_CHANGED_EX_T = BOOL(__cdecl*)(BOOL*);
    auto pWH_ModSettingsChangedEx =
        reinterpret_cast<WH_MOD_SETTINGS_CHANGED_EX_T>(
            GetProcAddress(m_modModule.get(), "_Z21Wh_ModSettingsChangedPi"));
    if (pWH_ModSettingsChangedEx) {
        BOOL bReload = FALSE;
        bool result = pWH_ModSettingsChangedEx(&bReload);
        *reload = bReload;
        return result;
    }

    using WH_MOD_SETTINGS_CHANGED_T = void(__cdecl*)();
    auto pWH_ModSettingsChanged = reinterpret_cast<WH_MOD_SETTINGS_CHANGED_T>(
        GetProcAddress(m_modModule.get(), "_Z21Wh_ModSettingsChangedv"));
    if (pWH_ModSettingsChanged) {
        pWH_ModSettingsChanged();
        return true;
    }

    return true;
}

PCWSTR LoadedMod::GetModName() {
    return m_modName.c_str();
}

PCWSTR LoadedMod::GetModVersion() {
    return m_modVersion.c_str();
}

PCWSTR LoadedMod::GetLibraryFileName() {
    return m_libraryFileName.c_str();
}

HMODULE LoadedMod::GetModModuleHandle() {
    return m_modModule.get();
}

BOOL LoadedMod::IsLogEnabled() {
    return m_loggingEnabled || m_debugLoggingEnabled;
}

void LoadedMod::Log(PCWSTR format, va_list args) {
    WCHAR logFormatted[1025];
    _vsnwprintf_s(logFormatted, _TRUNCATE, format, args);

    Logger::GetInstance().LogLine(L"[WH] [%s] %s\n", m_modName.c_str(),
                                  logFormatted);
}

int LoadedMod::GetIntValue(PCWSTR valueName, int defaultValue) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"valueName: %s", valueName);

    try {
        auto settings = StorageManager::GetInstance().GetModWritableConfig(
            m_modName.c_str(), L"LocalStorage", false);
        int value = settings->GetInt(valueName).value_or(defaultValue);
        VERBOSE(L"value: %d", value);
        return value;
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return defaultValue;
}

BOOL LoadedMod::SetIntValue(PCWSTR valueName, int value) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"valueName: %s", valueName);
    VERBOSE(L"value: %d", value);

    try {
        auto settings = StorageManager::GetInstance().GetModWritableConfig(
            m_modName.c_str(), L"LocalStorage", true);
        settings->SetInt(valueName, value);
        return TRUE;
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return FALSE;
}

size_t LoadedMod::GetStringValue(PCWSTR valueName,
                                 PWSTR stringBuffer,
                                 size_t bufferChars) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"valueName: %s", valueName);

    if (bufferChars == 0) {
        return 0;
    }

    try {
        auto settings = StorageManager::GetInstance().GetModWritableConfig(
            m_modName.c_str(), L"LocalStorage", false);
        auto value = settings->GetString(valueName).value_or(L"");
        if (value.length() <= bufferChars - 1) {
            wcscpy_s(stringBuffer, bufferChars, value.c_str());
            VERBOSE(L"value: %s", value.c_str());
            return value.length();
        } else {
            LOG(L"Buffer size too small: %zu < %zu", bufferChars - 1,
                value.length());
        }
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    stringBuffer[0] = L'\0';
    return 0;
}

BOOL LoadedMod::SetStringValue(PCWSTR valueName, PCWSTR value) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"valueName: %s", valueName);
    VERBOSE(L"value: %s", value);

    try {
        auto settings = StorageManager::GetInstance().GetModWritableConfig(
            m_modName.c_str(), L"LocalStorage", true);
        settings->SetString(valueName, value);
        return TRUE;
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return FALSE;
}

size_t LoadedMod::GetBinaryValue(PCWSTR valueName,
                                 void* buffer,
                                 size_t bufferSize) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"valueName: %s", valueName);

    try {
        auto settings = StorageManager::GetInstance().GetModWritableConfig(
            m_modName.c_str(), L"LocalStorage", false);
        auto value =
            settings->GetBinary(valueName).value_or(std::vector<BYTE>{});
        if (value.size() <= bufferSize) {
            memcpy(buffer, value.data(), value.size());
            return value.size();
        } else {
            LOG(L"Buffer size too small: %zu < %zu", bufferSize, value.size());
        }
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return 0;
}

BOOL LoadedMod::SetBinaryValue(PCWSTR valueName,
                               const void* buffer,
                               size_t bufferSize) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"valueName: %s", valueName);

    try {
        auto settings = StorageManager::GetInstance().GetModWritableConfig(
            m_modName.c_str(), L"LocalStorage", true);
        settings->SetBinary(valueName, reinterpret_cast<const BYTE*>(buffer),
                            bufferSize);
        return TRUE;
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return FALSE;
}

BOOL LoadedMod::DeleteValue(PCWSTR valueName) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"valueName: %s", valueName);

    try {
        auto settings = StorageManager::GetInstance().GetModWritableConfig(
            m_modName.c_str(), L"LocalStorage", true);
        settings->Remove(valueName);
        return TRUE;
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return FALSE;
}

BOOL LoadedMod::SetDynamicSelectOption(PCWSTR settingPath,
                                       PCWSTR value,
                                       PCWSTR label) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"settingPath: %s", settingPath);
    VERBOSE(L"value: %s", value);
    VERBOSE(L"label: %s", label);

    if (!IsValidDynamicSelectSettingPath(settingPath)) {
        LOG(L"Invalid dynamic select setting path");
        return FALSE;
    }

    try {
        auto valueName = DynamicSelectOptionsNamePrefix(settingPath) + value;
        auto settings = StorageManager::GetInstance().GetModWritableConfig(
            m_modName.c_str(), L"LocalStorage", true);
        settings->SetString(valueName.c_str(), label);
        return TRUE;
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return FALSE;
}

BOOL LoadedMod::DeleteDynamicSelectOption(PCWSTR settingPath, PCWSTR value) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"settingPath: %s", settingPath);
    VERBOSE(L"value: %s", value);

    if (!IsValidDynamicSelectSettingPath(settingPath)) {
        LOG(L"Invalid dynamic select setting path");
        return FALSE;
    }

    try {
        auto valueName = DynamicSelectOptionsNamePrefix(settingPath) + value;
        auto settings = StorageManager::GetInstance().GetModWritableConfig(
            m_modName.c_str(), L"LocalStorage", true);
        settings->Remove(valueName.c_str());
        return TRUE;
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return FALSE;
}

BOOL LoadedMod::ClearDynamicSelectOptions(PCWSTR settingPath) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"settingPath: %s", settingPath);

    if (!IsValidDynamicSelectSettingPath(settingPath)) {
        LOG(L"Invalid dynamic select setting path");
        return FALSE;
    }

    try {
        auto namePrefix = DynamicSelectOptionsNamePrefix(settingPath);
        auto settings = StorageManager::GetInstance().GetModWritableConfig(
            m_modName.c_str(), L"LocalStorage", true);

        // Collected first: removing a registry value while enumerating the key
        // shifts the enumeration indices.
        std::vector<std::wstring> valueNames;
        for (auto it = settings->EnumStringValues(); it; ++it) {
            if (it->first.starts_with(namePrefix)) {
                valueNames.push_back(it->first);
            }
        }

        for (const auto& valueName : valueNames) {
            settings->Remove(valueName.c_str());
        }

        return TRUE;
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return FALSE;
}

size_t LoadedMod::GetModStoragePath(PWSTR pathBuffer, size_t bufferChars) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    if (bufferChars == 0) {
        return 0;
    }

    try {
        auto modStoragePath =
            StorageManager::GetInstance().GetModStoragePath(m_modName.c_str());
        const auto& value = modStoragePath.native();
        if (value.length() <= bufferChars - 1) {
            wcscpy_s(pathBuffer, bufferChars, value.c_str());
            VERBOSE(L"value: %s", value.c_str());
            return value.length();
        } else {
            LOG(L"Buffer size too small: %zu < %zu", bufferChars - 1,
                value.length());
        }
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    pathBuffer[0] = L'\0';
    return 0;
}

int LoadedMod::GetIntSetting(PCWSTR valueName, va_list args) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"valueName: %s", valueName);

    try {
        va_list argsCopy;
        va_copy(argsCopy, args);  // https://stackoverflow.com/q/55274350
        std::wstring valueNameFormatted(_vscwprintf(valueName, argsCopy),
                                        L'\0');
        va_end(argsCopy);
        vswprintf_s(valueNameFormatted.data(), valueNameFormatted.length() + 1,
                    valueName, args);

        VERBOSE(L"valueNameFormatted: %s", valueNameFormatted.c_str());

        auto settings =
            GetModScopeConfig(m_modName.c_str(), m_configScope, L"Settings");
        int value = settings->GetInt(valueNameFormatted.c_str()).value_or(0);
        VERBOSE(L"value: %d", value);
        return value;
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return 0;
}

PCWSTR LoadedMod::GetStringSetting(PCWSTR valueName, va_list args) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"valueName: %s", valueName);

    try {
        va_list argsCopy;
        va_copy(argsCopy, args);  // https://stackoverflow.com/q/55274350
        std::wstring valueNameFormatted(_vscwprintf(valueName, argsCopy),
                                        L'\0');
        va_end(argsCopy);
        vswprintf_s(valueNameFormatted.data(), valueNameFormatted.length() + 1,
                    valueName, args);

        VERBOSE(L"valueNameFormatted: %s", valueNameFormatted.c_str());

        auto settings =
            GetModScopeConfig(m_modName.c_str(), m_configScope, L"Settings");
        auto value =
            settings->GetString(valueNameFormatted.c_str()).value_or(L"");

        auto valueAllocated = std::make_unique<WCHAR[]>(value.length() + 1);
        wcscpy_s(valueAllocated.get(), value.length() + 1, value.c_str());
        VERBOSE(L"value: %s", valueAllocated.get());
        return valueAllocated.release();
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return emptySettingStringValue;
}

void LoadedMod::FreeStringSetting(PCWSTR string) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    if (string != emptySettingStringValue) {
        delete[] string;
    }
}

BOOL LoadedMod::SetFunctionHook(void* targetFunction,
                                void* hookFunction,
                                void** originalFunction) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"Target: %p", targetFunction);
    VERBOSE(L"Hook: %p", hookFunction);

    if (!targetFunction) {
        LOG(L"Mod %s error: targetFunction is null", m_modName.c_str());
        return FALSE;
    }

    if (!hookFunction) {
        LOG(L"Mod %s error: hookFunction is null", m_modName.c_str());
        return FALSE;
    }

#ifdef WH_HOOKING_ENGINE_MINHOOK
    if (MH_IsOperationInProgressOnThisThread()) {
        LOG(L"Mod %s error: Called while this thread operates on hooks",
            m_modName.c_str());
        return FALSE;
    }

    // Covers the check below and the queueing as one step.
    auto lock = m_hookOperationsLock.lock_shared();

    if (m_uninitializing) {
        VERBOSE(L"Uninitializing, not allowed to set hooks");
        return FALSE;
    }

    MH_STATUS status =
        MH_CreateHookEx(reinterpret_cast<ULONG_PTR>(this), targetFunction,
                        hookFunction, originalFunction);
    if (status != MH_OK) {
        LOG(L"Mod %s error: MH_CreateHookEx returned %d", m_modName.c_str(),
            status);
        return FALSE;
    }

    status =
        MH_QueueEnableHookEx(reinterpret_cast<ULONG_PTR>(this), targetFunction);
    if (status != MH_OK) {
        LOG(L"Mod %s error: MH_QueueEnableHookEx returned %d",
            m_modName.c_str(), status);
        return FALSE;
    }

    return TRUE;
#elif WH_HOOKING_ENGINE == WH_HOOKING_ENGINE_NONE
    // For testing without a hooking engine.
    LOG(L"Mod %s error: No hooking engine", m_modName.c_str());
    return FALSE;
#else
#error "Unsupported hooking engine"
#endif  // WH_HOOKING_ENGINE
}

BOOL LoadedMod::RemoveFunctionHook(void* targetFunction) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"Target: %p", targetFunction);

    if (!targetFunction) {
        LOG(L"Mod %s error: targetFunction is null", m_modName.c_str());
        return FALSE;
    }

    if (!m_initialized) {
        VERBOSE(L"Not initialized, not allowed to remove hooks");
        return FALSE;
    }

    if (m_uninitializing) {
        VERBOSE(L"Uninitializing, not allowed to remove hooks");
        return FALSE;
    }

#ifdef WH_HOOKING_ENGINE_MINHOOK
    MH_STATUS status = MH_QueueDisableHookEx(reinterpret_cast<ULONG_PTR>(this),
                                             targetFunction);
    if (status != MH_OK) {
        LOG(L"Mod %s error: MH_QueueDisableHookEx returned %d",
            m_modName.c_str(), status);
        return FALSE;
    }

    return TRUE;
#elif WH_HOOKING_ENGINE == WH_HOOKING_ENGINE_NONE
    // For testing without a hooking engine.
    LOG(L"Mod %s error: No hooking engine", m_modName.c_str());
    return FALSE;
#else
#error "Unsupported hooking engine"
#endif  // WH_HOOKING_ENGINE
}

BOOL LoadedMod::ApplyHookOperations() {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    if (!m_initialized) {
        VERBOSE(L"Not initialized, not allowed to apply hooks");
        return FALSE;
    }

#ifdef WH_HOOKING_ENGINE_MINHOOK
    if (MH_IsOperationInProgressOnThisThread()) {
        LOG(L"Mod %s error: Called while this thread operates on hooks",
            m_modName.c_str());
        return FALSE;
    }

    // Covers the check and the reclaim below as one step with the apply. The
    // reclaim drops every hook that isn't enabled, which a hook being created
    // on another thread isn't yet.
    auto lock = m_hookOperationsLock.lock_exclusive();

    if (m_uninitializing) {
        VERBOSE(L"Uninitializing, not allowed to apply hooks");
        return FALSE;
    }

    MH_STATUS status = MH_ApplyQueuedEx(reinterpret_cast<ULONG_PTR>(this));
    if (status != MH_OK) {
        LOG(L"Mod %s error: MH_ApplyQueuedEx returned %d", m_modName.c_str(),
            status);
    }

    MH_STATUS removeDisabledHooksStatus =
        MH_RemoveDisabledHooksEx(reinterpret_cast<ULONG_PTR>(this));
    if (removeDisabledHooksStatus != MH_OK) {
        LOG(L"Mod %s error: MH_RemoveDisabledHooksEx returned %d",
            m_modName.c_str(), removeDisabledHooksStatus);
    }

    return status == MH_OK;
#elif WH_HOOKING_ENGINE == WH_HOOKING_ENGINE_NONE
    // For testing without a hooking engine.
    LOG(L"Mod %s error: No hooking engine", m_modName.c_str());
    return FALSE;
#else
#error "Unsupported hooking engine"
#endif  // WH_HOOKING_ENGINE
}

HANDLE LoadedMod::FindFirstSymbol(HMODULE module,
                                  PCWSTR symbolServer,
                                  BYTE* findData) {
    WH_FIND_SYMBOL_OPTIONS options = {
        .optionsSize = sizeof(options),
        .symbolServer = symbolServer,
    };
    WH_FIND_SYMBOL newFindData;
    HANDLE findHandle = FindFirstSymbol4(module, &options, &newFindData);
    if (!findHandle) {
        return nullptr;
    }

    struct {
        PCWSTR symbol;
        void* address;
    }* findDataOldStruct = (decltype(findDataOldStruct))findData;

    findDataOldStruct->symbol = newFindData.symbol;
    findDataOldStruct->address = newFindData.address;

    return findHandle;
}

HANDLE LoadedMod::FindFirstSymbol2(HMODULE module,
                                   PCWSTR symbolServer,
                                   WH_FIND_SYMBOL* findData) {
    WH_FIND_SYMBOL_OPTIONS options = {
        .optionsSize = sizeof(options),
        .symbolServer = symbolServer,
    };
    return FindFirstSymbol4(module, &options, findData);
}

HANDLE LoadedMod::FindFirstSymbol3(HMODULE module,
                                   const BYTE* options,
                                   WH_FIND_SYMBOL* findData) {
    struct {
        PCWSTR symbolServer;
        BOOL noUndecoratedSymbols;
    }* optionsOldStruct = (decltype(optionsOldStruct))options;

    WH_FIND_SYMBOL_OPTIONS optionsNewStruct = {
        .optionsSize = sizeof(optionsNewStruct),
        .symbolServer =
            optionsOldStruct ? optionsOldStruct->symbolServer : nullptr,
        .noUndecoratedSymbols =
            optionsOldStruct && optionsOldStruct->noUndecoratedSymbols,
    };
    return FindFirstSymbol4(module, &optionsNewStruct, findData);
}

HANDLE LoadedMod::FindFirstSymbol4(HMODULE module,
                                   const WH_FIND_SYMBOL_OPTIONS* options,
                                   WH_FIND_SYMBOL* findData) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    if (options && options->optionsSize != sizeof(WH_FIND_SYMBOL_OPTIONS)) {
        struct WH_FIND_SYMBOL_OPTIONS_V1 {
            size_t optionsSize;
            PCWSTR symbolServer;
            BOOL noUndecoratedSymbols;
        };
        static_assert(
            sizeof(WH_FIND_SYMBOL_OPTIONS) == sizeof(WH_FIND_SYMBOL_OPTIONS_V1),
            "Struct was updated, update this code too");

        LOG(L"Unsupported options->optionsSize value: %zu",
            options->optionsSize);
        return nullptr;
    }

    try {
        HMODULE moduleBase = module;
        if (!moduleBase) {
            moduleBase = GetModuleHandle(nullptr);
        }

        std::filesystem::path modulePath =
            wil::GetModuleFileName<std::wstring>(moduleBase);

        VERBOSE(L"Module: %p%s", moduleBase, !module ? L" (main)" : L"");
        VERBOSE(L"Path: %s", modulePath.c_str());
        VERBOSE(L"Version: %S",
                Functions::GetModuleVersion(moduleBase).c_str());

        std::wstring moduleName = modulePath.filename();
        LCMapStringEx(LOCALE_NAME_USER_DEFAULT, LCMAP_LOWERCASE, &moduleName[0],
                      wil::safe_cast<int>(moduleName.length()), &moduleName[0],
                      wil::safe_cast<int>(moduleName.length()), nullptr,
                      nullptr, 0);

        SetTask((L"Loading symbols... (" + moduleName + L")").c_str());

        auto activityStatusCleanup = wil::scope_exit(
            [this] { SetTask(m_initialized ? nullptr : L"Initializing..."); });

        SymbolEnum::Callbacks callbacks;

        AbortPoller abortPoller(this);

        callbacks.queryCancel = [&abortPoller]() {
            return abortPoller.ShouldAbort();
        };

        callbacks.notifyProgress = [this, &moduleName](int progress) {
            try {
                std::wstring status = L"Loading symbols... " +
                                      std::to_wstring(progress) + L"% (" +
                                      moduleName + L")";
                SetTask(status.c_str());
            } catch (const std::exception& e) {
                LOG(L"%S", e.what());
            }
        };

        SymbolEnum::UndecorateMode undecorateMode =
            SymbolEnum::UndecorateMode::Default;
        if (options && options->noUndecoratedSymbols) {
            undecorateMode = SymbolEnum::UndecorateMode::None;
        } else if (m_compatDemangling) {
            undecorateMode = SymbolEnum::UndecorateMode::OldVersionCompatible;
        }

        std::unique_ptr<SymbolEnum> symbolEnum;
        if (options && options->symbolServer && !*options->symbolServer) {
            // No symbol server, no lock needed.
            symbolEnum = std::make_unique<SymbolEnum>(
                modulePath.c_str(), moduleBase, L"", undecorateMode);
        } else {
            std::optional<CrossModMutex> symbolLoadLock;

            GUID pdbGuid;
            DWORD pdbAge;
            if (Functions::ModuleGetPDBInfo(moduleBase, &pdbGuid, &pdbAge)) {
                constexpr size_t kMaxPdbIdentifierLength =
                    sizeof("AAAAAAAABBBBCCCCDDDDEEEEEEEEEEEE12345678") - 1;
                WCHAR mutexIdentifier[sizeof("SymbolLoadLockMutex-") - 1 +
                                      kMaxPdbIdentifierLength + 1];
                swprintf_s(
                    mutexIdentifier,
                    L"SymbolLoadLockMutex-%08X%04X%04X%02X%02X%02X%02X%02X%"
                    L"02X%02X%02X%x",
                    pdbGuid.Data1, pdbGuid.Data2, pdbGuid.Data3,
                    pdbGuid.Data4[0], pdbGuid.Data4[1], pdbGuid.Data4[2],
                    pdbGuid.Data4[3], pdbGuid.Data4[4], pdbGuid.Data4[5],
                    pdbGuid.Data4[6], pdbGuid.Data4[7], pdbAge);

                symbolLoadLock.emplace(mutexIdentifier);
                if (!*symbolLoadLock) {
                    symbolLoadLock.reset();
                }
            }

            // If lock is not acquired, try loading a local symbol file first.
            // If it fails, wait for the lock before proceeding with the symbol
            // server to avoid multiple processes downloading the same file.
            if (symbolLoadLock &&
                !symbolLoadLock->Acquire(/*milliseconds=*/0)) {
                try {
                    // Try loading a local symbol file first.
                    symbolEnum = std::make_unique<SymbolEnum>(
                        modulePath.c_str(), moduleBase, L"", undecorateMode);
                } catch (const std::exception& e) {
                    VERBOSE(L"Failed to load local symbol file: %S", e.what());

                    SetTask((L"Waiting for symbols... (" + moduleName + L")")
                                .c_str());

                    symbolLoadLock->Acquire();

                    // In case the mod was disabled, abort without starting the
                    // symbol server flow.
                    if (ShouldAbortLongOperation()) {
                        VERBOSE(L"Aborting symbol loading");
                        return nullptr;
                    }

                    SetTask(
                        (L"Loading symbols... (" + moduleName + L")").c_str());
                }
            }

            if (!symbolEnum) {
                symbolEnum = std::make_unique<SymbolEnum>(
                    modulePath.c_str(), moduleBase,
                    options ? options->symbolServer : nullptr, undecorateMode,
                    std::move(callbacks));
            }
        }

        if (!FindNextSymbol2(symbolEnum.get(), findData)) {
            VERBOSE(L"No symbols found");
            return nullptr;
        }

        return symbolEnum.release();
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return nullptr;
}

BOOL LoadedMod::FindNextSymbol(HANDLE symSearch, BYTE* findData) {
    WH_FIND_SYMBOL newFindData;
    if (!FindNextSymbol2(symSearch, &newFindData)) {
        return FALSE;
    }

    struct {
        PCWSTR symbol;
        void* address;
    }* findDataOldStruct = (decltype(findDataOldStruct))findData;

    findDataOldStruct->symbol = newFindData.symbol;
    findDataOldStruct->address = newFindData.address;

    return TRUE;
}

BOOL LoadedMod::FindNextSymbol2(HANDLE symSearch, WH_FIND_SYMBOL* findData) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE_QUIET();

    try {
        auto symbolEnum = static_cast<SymbolEnum*>(symSearch);

        auto symbol = symbolEnum->GetNextSymbol();
        if (!symbol) {
            return FALSE;
        }

        findData->address = symbol->address;
        findData->symbol =
            symbol->nameUndecorated ? symbol->nameUndecorated : L"";
        findData->symbolDecorated = symbol->name ? symbol->name : L"";

        return TRUE;
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return FALSE;
}

void LoadedMod::FindCloseSymbol(HANDLE symSearch) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    auto symbolEnum = static_cast<SymbolEnum*>(symSearch);
    delete symbolEnum;
}

BOOL LoadedMod::HookSymbols(HMODULE module,
                            const WH_SYMBOL_HOOK* symbolHooks,
                            size_t symbolHooksCount,
                            const WH_HOOK_SYMBOLS_OPTIONS* options) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    struct WH_HOOK_SYMBOLS_OPTIONS_CURRENT {
        size_t optionsSize;
        PCWSTR symbolServer;
        BOOL noUndecoratedSymbols;
        PCWSTR onlineCacheUrl;
    };
    static_assert(sizeof(WH_HOOK_SYMBOLS_OPTIONS) ==
                      sizeof(WH_HOOK_SYMBOLS_OPTIONS_CURRENT),
                  "Struct was updated, update this code too");

    struct WH_HOOK_SYMBOLS_OPTIONS_V1 {
        size_t optionsSize;
        PCWSTR symbolServer;
        BOOL noUndecoratedSymbols;
    };

    WH_HOOK_SYMBOLS_OPTIONS optionsResolved;

    switch (options ? options->optionsSize : 0) {
        case sizeof(WH_HOOK_SYMBOLS_OPTIONS):
            optionsResolved = *options;
            break;

        case sizeof(WH_HOOK_SYMBOLS_OPTIONS_V1): {
            const WH_HOOK_SYMBOLS_OPTIONS_V1* optionsV1 =
                reinterpret_cast<const WH_HOOK_SYMBOLS_OPTIONS_V1*>(options);
            optionsResolved = {
                .optionsSize = sizeof(optionsResolved),
                .symbolServer = optionsV1->symbolServer,
                .noUndecoratedSymbols = optionsV1->noUndecoratedSymbols,
            };
            break;
        }

        case 0:
            optionsResolved = {
                .optionsSize = sizeof(optionsResolved),
            };
            break;

        default:
            LOG(L"Unsupported options->optionsSize value: %zu",
                options->optionsSize);
            return FALSE;
    }

    if (!module) {
        LOG(L"Module handle is null");
        return FALSE;
    }

    if (symbolHooksCount == 0) {
        return TRUE;
    }

    if (!symbolHooks) {
        LOG(L"symbolHooks is null");
        return FALSE;
    }

    std::optional<CrossModMutex> symbolLoadLock;

    try {
        auto hookSymbolsSession =
            HookSymbolsSession(this, module, symbolHooks, symbolHooksCount);

#if !defined(_M_ARM64)
        if (hookSymbolsSession.IsTargetModuleHybrid()) {
            auto settings = StorageManager::GetInstance().GetModWritableConfig(
                m_modName.c_str(), L"LocalStorage", false);

            // By default, hybrid modules are not supported on non-ARM64
            // architectures. A large amount of the code in such modules is
            // ARM64EC, which is not supported by the hooking engine.
            //
            // Currently, as a temporary escape hatch, a mod can set the value
            // below to customize this behavior.
            switch (
                settings->GetInt(L"hook_symbols_non_arm64_hybrid_modules_mode")
                    .value_or(0)) {
                default:
                    LOG(L"Hybrid modules are currently only supported on "
                        L"ARM64");
                    return FALSE;

                case 1:
                    // Proceed as usual.
                    break;

                case 2:
                    // Do nothing but return TRUE, can be useful for mods which
                    // can provide partial functionality without the symbol
                    // hooks.
                    return TRUE;
            }
        }
#endif

        // Disable throttling when logging is enabled, to help with
        // troubleshooting.
        //
        // If the mod is loaded on startup, allow cached errors for throttling
        // to prevent the mod from trying to load symbols again and again for
        // each newly created process in case of an error.
        //
        // If the mod is loaded later, allow cached errors for throttling for a
        // shorter time, so that the mod can try to load symbols again after
        // disabling and re-enabling the mod.
        std::optional<ULONGLONG> cachedErrorForThrottleMaxTime =
            (m_loggingEnabled || m_debugLoggingEnabled)
                ? std::nullopt
                : std::make_optional(m_loadedOnStartup
                                         ? 4 * wil::filetime_duration::one_hour
                                         : wil::filetime_duration::one_minute);

        switch (hookSymbolsSession.ResolveSymbolsFromCache(
            cachedErrorForThrottleMaxTime)) {
            case HookSymbolsSession::ResolveSymbolsFromCacheResult::kSuccess:
                if (hookSymbolsSession.AreAllSymbolsResolved()) {
                    return hookSymbolsSession.ApplyPendingHooks();
                }
                break;

            case HookSymbolsSession::ResolveSymbolsFromCacheResult::
                kCachedErrorForThrottle:
                VERBOSE(L"Returning FALSE due to a previous failure");
                return FALSE;
        }

        VERBOSE(L"Couldn't resolve all symbols from local cache");

        SetTask((L"Waiting for symbols... (" +
                 hookSymbolsSession.GetTargetModuleFileName() + L")")
                    .c_str());

        auto activityStatusCleanup = wil::scope_exit(
            [this] { SetTask(m_initialized ? nullptr : L"Initializing..."); });

        std::wstring mutexIdentieir = L"SymbolGetOnlineCacheMutex_";
        mutexIdentieir += m_modName;
        mutexIdentieir += L'_';
        mutexIdentieir += hookSymbolsSession.GetCacheStrKey();

        // At this point, if the mod is loaded into multiple processes, all of
        // them will try to use the online cache. Use a cross-mod mutex, and
        // hopefully the first mod to acquire it will get and store the online
        // cache. Then, the other processes will be able to use it without
        // having to go online too.
        symbolLoadLock.emplace(mutexIdentieir.c_str());
        if (!*symbolLoadLock || !symbolLoadLock->Acquire()) {
            symbolLoadLock.reset();
        }

        SetTask((L"Loading symbols... (" +
                 hookSymbolsSession.GetTargetModuleFileName() + L")")
                    .c_str());

        if (symbolLoadLock) {
            // Retry resolving symbols from cache after acquiring the lock.
            switch (hookSymbolsSession.ResolveSymbolsFromCache(
                cachedErrorForThrottleMaxTime)) {
                case HookSymbolsSession::ResolveSymbolsFromCacheResult::
                    kSuccess:
                    if (hookSymbolsSession.AreAllSymbolsResolved()) {
                        return hookSymbolsSession.ApplyPendingHooks();
                    }
                    break;

                case HookSymbolsSession::ResolveSymbolsFromCacheResult::
                    kCachedErrorForThrottle:
                    VERBOSE(L"Returning FALSE due to a previous failure");
                    return FALSE;
            }
        } else {
            LOG(L"Couldn't acquire the symbol load lock");
        }

        auto scopeUpdateSymbolsCacheWithErrorForThrottle =
            wil::scope_exit([this, &hookSymbolsSession]() {
                // A load that stopped because the mod is going away says
                // nothing about whether the symbols can be resolved, so it
                // must not throttle the next attempt.
                if (ShouldAbortLongOperation()) {
                    return;
                }

                hookSymbolsSession.UpdateSymbolsCacheWithErrorForThrottle();
            });

        // The resolved offsets are cached even if a hook couldn't be set, since
        // resolving them is what succeeded, and what the cache is about.
        auto applyHooksAndUpdateCache =
            [&hookSymbolsSession,
             &scopeUpdateSymbolsCacheWithErrorForThrottle]() {
                bool allHooksSet = hookSymbolsSession.ApplyPendingHooks();
                hookSymbolsSession.UpdateSymbolsCache();
                scopeUpdateSymbolsCacheWithErrorForThrottle.release();
                return allHooksSet;
            };

        auto onlineCache =
            HookSymbolsGetOnlineCache(optionsResolved.onlineCacheUrl,
                                      hookSymbolsSession.GetCacheStrKey())
                .value_or(L"");
        if (!onlineCache.empty()) {
            const auto& cacheStrKey = hookSymbolsSession.GetCacheStrKey();
            VERBOSE(
                L"Using online symbol cache %.*s: %.*s",
                wil::safe_cast<int>(cacheStrKey.length()), cacheStrKey.data(),
                wil::safe_cast<int>(onlineCache.length()), onlineCache.data());

            hookSymbolsSession.ResolveSymbolsFromCacheString(onlineCache);
            if (hookSymbolsSession.AreAllSymbolsResolved()) {
                return applyHooksAndUpdateCache();
            }
        }

        VERBOSE(L"Couldn't resolve all symbols from online cache");

        // In case the mod was disabled, abort without starting the symbol
        // server flow.
        if (ShouldAbortLongOperation()) {
            VERBOSE(L"Aborting symbol loading");
            return FALSE;
        }

        WH_FIND_SYMBOL findSymbol;
        WH_FIND_SYMBOL_OPTIONS findFirstSymbolOptions = {
            .optionsSize = sizeof(findFirstSymbolOptions),
            .symbolServer = optionsResolved.symbolServer,
            .noUndecoratedSymbols = optionsResolved.noUndecoratedSymbols,
        };
        HANDLE findSymbolHandle =
            FindFirstSymbol4(module, &findFirstSymbolOptions, &findSymbol);
        if (!findSymbolHandle) {
            return FALSE;
        }

        // Prefer closing the handle on function exit, not earlier. Closing the
        // handle unloads the MSDIA library, and that was observed to cause
        // hangs if Application Verifier is used. Example:
        // https://github.com/ramensoftware/windhawk-mods/issues/920
        // By closing the handle on function exit, at least the symbol offsets
        // will be written to cache, so symbols will just be loaded from cache
        // on the next try.
        auto findSymbolHandleScopeClose = wil::scope_exit(
            [this, findSymbolHandle]() { FindCloseSymbol(findSymbolHandle); });

        do {
            PCWSTR symbol = optionsResolved.noUndecoratedSymbols
                                ? findSymbol.symbolDecorated
                                : findSymbol.symbol;
            if (!symbol || !hookSymbolsSession.OnSymbolResolved(
                               symbol, findSymbol.address)) {
                continue;
            }

            if (hookSymbolsSession.AreAllSymbolsResolved()) {
                break;
            }
        } while (FindNextSymbol2(findSymbolHandle, &findSymbol));

        if (!hookSymbolsSession.AreAllSymbolsResolved()) {
            hookSymbolsSession.MarkUnresolvedSymbolsAsMissing();
            if (!hookSymbolsSession.AreAllSymbolsResolved()) {
                return FALSE;
            }
        }

        return applyHooksAndUpdateCache();
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return FALSE;
}

BOOL LoadedMod::Disasm(void* address, WH_DISASM_RESULT* result) {
#if defined(_M_ARM64)
    int rc = aarch64_decompose_and_disassemble(
        reinterpret_cast<ULONG_PTR>(address),
        *reinterpret_cast<DWORD*>(address), result->text, sizeof(result->text));
    if (rc) {
        LOG(L"Mod %s error: aarch64_decompose_and_disassemble returned %d",
            m_modName.c_str(), rc);
        return FALSE;
    }

    result->length = sizeof(DWORD);

    return TRUE;
#else
#if defined(_M_IX86)
    auto machineMode = ZYDIS_MACHINE_MODE_LEGACY_32;
#elif defined(_M_X64)
    auto machineMode = ZYDIS_MACHINE_MODE_LONG_64;
#else
#error "Unsupported architecture"
#endif

    ZydisDisassembledInstruction instruction;
    ZyanStatus status = ZydisDisassembleIntel(
        /* machine_mode:    */ machineMode,
        /* runtime_address: */ (ZyanU64)address,
        /* buffer:          */ address,
        /* length:          */ ZYDIS_MAX_INSTRUCTION_LENGTH,
        /* instruction:     */ &instruction);
    if (!ZYAN_SUCCESS(status)) {
        LOG(L"Mod %s error: ZydisDisassembleIntel returned %u",
            m_modName.c_str(), status);
        return FALSE;
    }

    result->length = instruction.info.length;
    strcpy_s(result->text, instruction.text);

    return TRUE;
#endif  // defined(_M_ARM64)
}

const WH_URL_CONTENT* LoadedMod::GetUrlContent(
    PCWSTR url,
    const WH_GET_URL_CONTENT_OPTIONS* options) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();
    VERBOSE(L"URL: %s", url);
    VERBOSE(L"Target file path: %s", options && options->targetFilePath
                                         ? options->targetFilePath
                                         : L"(none)");

    if (options && options->optionsSize != sizeof(WH_GET_URL_CONTENT_OPTIONS)) {
        struct WH_GET_URL_CONTENT_OPTIONS_V1 {
            size_t optionsSize;
            PCWSTR targetFilePath;
        };
        static_assert(sizeof(WH_GET_URL_CONTENT_OPTIONS) ==
                          sizeof(WH_GET_URL_CONTENT_OPTIONS_V1),
                      "Struct was updated, update this code too");

        LOG(L"Unsupported options->optionsSize value: %zu",
            options->optionsSize);
        return nullptr;
    }

    if (ShouldAbortLongOperation()) {
        VERBOSE(L"Aborting URL content retrieval");
        return nullptr;
    }

    // Avoid having winhttp.dll in the import table, since it might not be
    // available in all cases, e.g. sandboxed processes.
    using WinHttpCloseHandle_t = decltype(&WinHttpCloseHandle);
    using WinHttpOpen_t = decltype(&WinHttpOpen);
    using WinHttpConnect_t = decltype(&WinHttpConnect);
    using WinHttpQueryHeaders_t = decltype(&WinHttpQueryHeaders);
    using WinHttpReceiveResponse_t = decltype(&WinHttpReceiveResponse);
    using WinHttpSendRequest_t = decltype(&WinHttpSendRequest);
    using WinHttpOpenRequest_t = decltype(&WinHttpOpenRequest);
    using WinHttpQueryDataAvailable_t = decltype(&WinHttpQueryDataAvailable);
    using WinHttpReadData_t = decltype(&WinHttpReadData);
    using WinHttpCrackUrl_t = decltype(&WinHttpCrackUrl);

    class WinHttpFunctions {
       public:
        wil::unique_hmodule module;

        WinHttpCloseHandle_t CloseHandle = nullptr;
        WinHttpOpen_t Open = nullptr;
        WinHttpConnect_t Connect = nullptr;
        WinHttpQueryHeaders_t QueryHeaders = nullptr;
        WinHttpReceiveResponse_t ReceiveResponse = nullptr;
        WinHttpSendRequest_t SendRequest = nullptr;
        WinHttpOpenRequest_t OpenRequest = nullptr;
        WinHttpQueryDataAvailable_t QueryDataAvailable = nullptr;
        WinHttpReadData_t ReadData = nullptr;
        WinHttpCrackUrl_t CrackUrl = nullptr;

        WinHttpFunctions() {
            wil::unique_hmodule winhttpModule{LoadLibraryEx(
                L"winhttp.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32)};
            if (!winhttpModule) {
                LOG(L"Failed to load winhttp.dll");
                return;
            }

            HMODULE moduleRaw = winhttpModule.get();

            CloseHandle = reinterpret_cast<WinHttpCloseHandle_t>(
                GetProcAddress(moduleRaw, "WinHttpCloseHandle"));
            Open = reinterpret_cast<WinHttpOpen_t>(
                GetProcAddress(moduleRaw, "WinHttpOpen"));
            Connect = reinterpret_cast<WinHttpConnect_t>(
                GetProcAddress(moduleRaw, "WinHttpConnect"));
            QueryHeaders = reinterpret_cast<WinHttpQueryHeaders_t>(
                GetProcAddress(moduleRaw, "WinHttpQueryHeaders"));
            ReceiveResponse = reinterpret_cast<WinHttpReceiveResponse_t>(
                GetProcAddress(moduleRaw, "WinHttpReceiveResponse"));
            SendRequest = reinterpret_cast<WinHttpSendRequest_t>(
                GetProcAddress(moduleRaw, "WinHttpSendRequest"));
            OpenRequest = reinterpret_cast<WinHttpOpenRequest_t>(
                GetProcAddress(moduleRaw, "WinHttpOpenRequest"));
            QueryDataAvailable = reinterpret_cast<WinHttpQueryDataAvailable_t>(
                GetProcAddress(moduleRaw, "WinHttpQueryDataAvailable"));
            ReadData = reinterpret_cast<WinHttpReadData_t>(
                GetProcAddress(moduleRaw, "WinHttpReadData"));
            CrackUrl = reinterpret_cast<WinHttpCrackUrl_t>(
                GetProcAddress(moduleRaw, "WinHttpCrackUrl"));

            if (!CloseHandle || !Open || !Connect || !QueryHeaders ||
                !ReceiveResponse || !SendRequest || !OpenRequest ||
                !QueryDataAvailable || !ReadData || !CrackUrl) {
                LOG(L"Failed to get all winhttp.dll functions");
                return;
            }

            module = std::move(winhttpModule);
        }
    };

    WinHttpFunctions winhttp;

    if (!winhttp.module) {
        LOG(L"WinHttp functions are not available");
        return nullptr;
    }

    try {
        wil::unique_hfile targetFile;
        PCWSTR targetFilePath = options ? options->targetFilePath : nullptr;
        if (targetFilePath) {
            targetFile.reset(CreateFile(targetFilePath, GENERIC_WRITE,
                                        FILE_SHARE_READ, nullptr, CREATE_ALWAYS,
                                        FILE_ATTRIBUTE_NORMAL, nullptr));
            THROW_LAST_ERROR_IF(!targetFile);
        }

        URL_COMPONENTS urlComp = {sizeof(urlComp)};
        urlComp.dwHostNameLength = (DWORD)-1;
        urlComp.dwUrlPathLength = (DWORD)-1;
        urlComp.dwExtraInfoLength = (DWORD)-1;
        THROW_IF_WIN32_BOOL_FALSE(winhttp.CrackUrl(url, 0, 0, &urlComp));

        HINTERNET session{winhttp.Open(L"Windhawk/" VER_FILE_VERSION_WSTR,
                                       WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                                       WINHTTP_NO_PROXY_NAME,
                                       WINHTTP_NO_PROXY_BYPASS, 0)};
        THROW_LAST_ERROR_IF_NULL(session);

        auto sessionCleanup = wil::scope_exit(
            [&winhttp, session] { winhttp.CloseHandle(session); });

        HINTERNET connect{winhttp.Connect(
            session,
            std::wstring(urlComp.lpszHostName, urlComp.dwHostNameLength)
                .c_str(),
            urlComp.nPort, 0)};
        THROW_LAST_ERROR_IF_NULL(connect);

        auto connectCleanup = wil::scope_exit(
            [&winhttp, connect] { winhttp.CloseHandle(connect); });

        std::wstring urlObjectName(urlComp.lpszUrlPath,
                                   urlComp.dwUrlPathLength);
        urlObjectName.append(urlComp.lpszExtraInfo, urlComp.dwExtraInfoLength);

        HINTERNET request{winhttp.OpenRequest(
            connect, L"GET", urlObjectName.c_str(), nullptr, WINHTTP_NO_REFERER,
            WINHTTP_DEFAULT_ACCEPT_TYPES,
            urlComp.nScheme == INTERNET_SCHEME_HTTPS ? WINHTTP_FLAG_SECURE
                                                     : 0)};
        THROW_LAST_ERROR_IF_NULL(request);

        auto requestCleanup = wil::scope_exit(
            [&winhttp, request] { winhttp.CloseHandle(request); });

        THROW_IF_WIN32_BOOL_FALSE(
            winhttp.SendRequest(request, WINHTTP_NO_ADDITIONAL_HEADERS, 0,
                                WINHTTP_NO_REQUEST_DATA, 0, 0, 0));

        THROW_IF_WIN32_BOOL_FALSE(winhttp.ReceiveResponse(request, nullptr));

        DWORD statusCode = 0;
        DWORD statusCodeSize = sizeof(statusCode);
        THROW_IF_WIN32_BOOL_FALSE(winhttp.QueryHeaders(
            request, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            WINHTTP_HEADER_NAME_BY_INDEX, &statusCode, &statusCodeSize,
            WINHTTP_NO_HEADER_INDEX));

        auto content = std::make_unique<WH_URL_CONTENT>();
        content->statusCode = statusCode;

        AbortPoller abortPoller(this);

        std::string chunk;
        std::vector<std::string> chunks;
        DWORD downloaded = 0;
        size_t downloadedTotal = 0;
        constexpr size_t kMaxInMemoryUrlBytes = 64 * 1024 * 1024;
        do {
            if (abortPoller.ShouldAbort()) {
                VERBOSE(L"Aborting URL content retrieval");
                return nullptr;
            }

            DWORD size = 0;
            THROW_IF_WIN32_BOOL_FALSE(
                winhttp.QueryDataAvailable(request, &size));

            if (size == 0) {
                break;
            }

            if (!targetFile &&
                (size > kMaxInMemoryUrlBytes ||
                 downloadedTotal > kMaxInMemoryUrlBytes - size)) {
                LOG(L"Aborting URL content retrieval: in-memory limit (%zu "
                    L"bytes) exceeded",
                    kMaxInMemoryUrlBytes);
                return nullptr;
            }

            chunk.resize(size);
            THROW_IF_WIN32_BOOL_FALSE(winhttp.ReadData(
                request, (PVOID)chunk.data(), size, &downloaded));

            if (targetFile) {
                DWORD written = 0;
                THROW_IF_WIN32_BOOL_FALSE(WriteFile(targetFile.get(),
                                                    chunk.data(), downloaded,
                                                    &written, nullptr));
                THROW_WIN32_IF(ERROR_WRITE_FAULT, written != downloaded);
            } else {
                chunk.resize(downloaded);
                chunks.push_back(std::move(chunk));
                chunk.clear();
            }

            downloadedTotal += downloaded;
        } while (downloaded > 0);

        if (targetFile) {
            content->data = nullptr;
        } else {
            auto data = std::make_unique<char[]>(downloadedTotal + 1);
            size_t dataIter = 0;
            for (const auto& chunk : chunks) {
                std::copy(chunk.begin(), chunk.end(), data.get() + dataIter);
                dataIter += chunk.size();
            }
            data[dataIter] = '\0';
            content->data = data.release();
        }

        content->length = downloadedTotal;

        return content.release();
    } catch (const std::exception& e) {
        LogFunctionError(e);
    }

    return nullptr;
}

void LoadedMod::FreeUrlContent(const WH_URL_CONTENT* content) {
    auto modDebugLoggingScope = MOD_DEBUG_LOGGING_SCOPE();

    if (content) {
        delete[] content->data;
        delete content;
    }
}

bool LoadedMod::ShouldAbortLongOperation() {
    if (m_longOperationAborted) {
        return true;
    }

    try {
        ModConfigScope configScope;
        if (m_uninitializing ||
            !Mod::ShouldLoadInRunningProcess(m_modName.c_str(), &configScope) ||
            configScope != m_configScope ||
            CustomizationSession::IsEndingSoon()) {
            m_longOperationAborted = true;
            return true;
        }
    } catch (const std::exception& e) {
        LOG(L"%S", e.what());
    }

    return false;
}

bool LoadedMod::AbortPoller::ShouldAbort() {
    // Ahead of the rate limit below, so that an answer which is already settled
    // isn't withheld for another second.
    if (m_mod->m_longOperationAborted) {
        return true;
    }

    DWORD tick = GetTickCount();
    if (tick - m_lastCheckTick < 1000) {
        return false;
    }

    m_lastCheckTick = tick;

    return m_mod->ShouldAbortLongOperation();
}

std::optional<std::wstring> LoadedMod::HookSymbolsGetOnlineCache(
    PCWSTR onlineCacheBaseUrl,
    std::wstring_view cacheStrKey) {
    std::wstring onlineCacheUrl;
    if (onlineCacheBaseUrl) {
        onlineCacheUrl = onlineCacheBaseUrl;
        if (!onlineCacheUrl.empty() && onlineCacheUrl.back() != L'/') {
            onlineCacheUrl += L'/';
        }
    } else if (!m_modName.starts_with(L"local@") &&
               !m_modName.starts_with(L"external@")) {
        // The cache is built for the mod catalog's mods only.
        onlineCacheUrl =
            L"https://ramensoftware.github.io/windhawk-mod-symbol-cache/";
        onlineCacheUrl += m_modName;
        onlineCacheUrl += L'/';
    }

    if (onlineCacheUrl.empty()) {
        VERBOSE(L"Skipping online symbol cache");
        return std::wstring();
    }

    onlineCacheUrl += cacheStrKey;
    onlineCacheUrl += L".txt";

    // Keep trying shortly after launch in case it takes some time for internet
    // connectivity to be established on startup.
    ULONGLONG sessionCreationTime = wil::filetime::to_int64(
        CustomizationSession::GetSessionManagerProcessCreationTime());

    for (int i = 0;; i++) {
        if (i > 0) {
            ULONGLONG now =
                wil::filetime::to_int64(wil::filetime::get_system_time());
            if (now < sessionCreationTime ||
                now > sessionCreationTime +
                          wil::filetime_duration::one_second * 30) {
                break;
            }

            // In case the mod was disabled, abort.
            if (ShouldAbortLongOperation()) {
                VERBOSE(L"Aborting getting online symbol cache");
                return std::nullopt;
            }

            Sleep(5000);

            VERBOSE(L"Getting online symbol cache (attempt %d)", i + 1);
        } else {
            VERBOSE(L"Getting online symbol cache");
        }

        const WH_URL_CONTENT* onlineCacheUrlContent =
            GetUrlContent(onlineCacheUrl.c_str(), nullptr);
        if (!onlineCacheUrlContent) {
            LOG(L"Couldn't contact the online cache server");
            continue;
        }

        auto scopeFreeUrlContent =
            wil::scope_exit([this, onlineCacheUrlContent]() {
                FreeUrlContent(onlineCacheUrlContent);
            });

        if (onlineCacheUrlContent->statusCode == 200) {
            return std::wstring(
                onlineCacheUrlContent->data,
                onlineCacheUrlContent->data + onlineCacheUrlContent->length);
        }

        if (onlineCacheUrlContent->statusCode == 404) {
            VERBOSE(L"Online cache not found");
            return std::wstring();
        }

        LOG(L"Online cache server returned status %d",
            onlineCacheUrlContent->statusCode);
    }

    VERBOSE(
        L"In case of a firewall, you can open cmd as administrator and run the "
        L"following command, then disable and re-enable the mod:");
    VERBOSE(
        LR"(for /f "delims=" %%I in ('curl -f %s') do @reg add "HKLM\SOFTWARE\Windhawk\Engine\ModsWritable\%s\SymbolCache" /t REG_SZ /v %.*s /d "%%I" /f)",
        onlineCacheUrl.c_str(), m_modName.c_str(),
        wil::safe_cast<int>(cacheStrKey.length()), cacheStrKey.data());
    VERBOSE(
        L"Note: If using the portable version of Windhawk, the equivalent .ini "
        L"file needs to be edited instead");

    return std::nullopt;
}

void LoadedMod::SetTask(PCWSTR task) {
    try {
        m_modTaskWriter.Set(task);
    } catch (const std::exception& e) {
        LOG(L"%S", e.what());
    }
}

void LoadedMod::LogFunctionError(const std::exception& e) {
    LOG(L"Mod %s error: %S", m_modName.c_str(), e.what());
}

Mod::Mod(PCWSTR modName, ModConfigScope configScope)
    : m_modName(modName),
      m_configScope(std::move(configScope)),
      m_modStatusWriter(SessionMetadata::kCategoryModStatus, modName) {
    SetStatus(L"Pending...");
}

bool Mod::Load(bool loadedOnStartup) {
    if (m_loadedMod) {
        throw std::logic_error("Already loaded");
    }

    // Ahead of the bail-outs below, so that no way out of a load attempt leaves
    // the mod at the "Pending..." status the constructor published.
    auto setStatusOnExit = wil::scope_exit(
        [this] { SetStatus(m_loadedMod ? L"Loaded" : L"Unloaded"); });

    ModConfigTrees config(m_modName.c_str(), m_configScope);
    auto modVersion = config.Global().GetString(L"Version").value_or(L"-");

    if (IsModBanned(m_modName, modVersion)) {
        return false;
    }

    m_changeMarker = MakeChangeMarker(config);

    bool loggingEnabled =
        config.Scopeable().GetInt(L"LoggingEnabled").value_or(0);
    bool debugLoggingEnabled =
        config.Scopeable().GetInt(L"DebugLoggingEnabled").value_or(0);

    m_loadedMod = std::make_unique<LoadedMod>(
        m_modName.c_str(), modVersion.c_str(),
        m_changeMarker.libraryFileName.c_str(), m_configScope, loadedOnStartup,
        loggingEnabled, debugLoggingEnabled);

    SetStatus(L"Loading...");

    if (!m_loadedMod->Initialize()) {
        m_loadedMod.reset();
        return false;
    }

    return true;
}

void Mod::AfterInit() {
    if (m_loadedMod) {
        m_loadedMod->AfterInit();
    }
}

void Mod::BeforeUninit() {
    if (m_loadedMod) {
        m_loadedMod->BeforeUninit();
    }
}

void Mod::Uninitialize() {
    if (m_loadedMod) {
        m_loadedMod->Uninitialize();
    }
}

bool Mod::ApplyChangedSettings(bool* reload) {
    *reload = false;

    ModConfigTrees config(m_modName.c_str(), m_configScope);

    ChangeMarker previousChangeMarker =
        std::exchange(m_changeMarker, MakeChangeMarker(config));

    if (m_changeMarker.libraryFileName !=
        previousChangeMarker.libraryFileName) {
        *reload = true;
        return true;
    }

    if (m_changeMarker.settingsChangeTime !=
        previousChangeMarker.settingsChangeTime) {
        if (!m_loadedMod) {
            *reload = true;
            return true;
        }

        if (!m_loadedMod->SettingsChanged(reload)) {
            return false;
        }
    }

    if (m_loadedMod) {
        m_loadedMod->EnableLogging(
            config.Scopeable().GetInt(L"LoggingEnabled").value_or(0));

        m_loadedMod->EnableDebugLogging(
            config.Scopeable().GetInt(L"DebugLoggingEnabled").value_or(0));
    }

    return true;
}

void Mod::Unload() {
    m_loadedMod.reset();
    SetStatus(L"Unloaded");
}

HMODULE Mod::GetLoadedModModuleHandle() {
    return m_loadedMod ? m_loadedMod->GetModModuleHandle() : nullptr;
}

const ModConfigScope& Mod::GetConfigScope() const {
    return m_configScope;
}

// static
Mod::ResolvedConfigScope Mod::ResolveConfigScope(
    PCWSTR modName,
    const std::optional<std::wstring>& userSid) {
    if (userSid && !StorageManager::GetInstance().IsPortable()) {
        ModConfigScope userScope{.userSid = userSid};
        auto userConfig = GetModScopeConfig(modName, userScope, nullptr);
        auto disabled = userConfig->GetInt(L"Disabled");
        if (disabled && userConfig->GetInt(L"UserScoped").value_or(0) != 0) {
            return {.scope = std::move(userScope),
                    .userDisabled = *disabled != 0};
        }
    }

    return {};
}

// static
bool Mod::ShouldLoadInRunningProcess(PCWSTR modName,
                                     ModConfigScope* configScope) {
    auto resolvedScope = ResolveConfigScope(modName, ModConfigUser::GetSid());
    ModConfigTrees config(modName, resolvedScope.scope);
    bool disabled = IsModDisabled(resolvedScope, config);

    if (configScope) {
        *configScope = std::move(resolvedScope.scope);
    }

    if (disabled || !DoesModArchitectureMatch(config)) {
        return false;
    }

    PCWSTR hostedModId = ToolModProcess::GetHostedModId();
    bool isHostedMod = hostedModId && wcscmp(hostedModId, modName) == 0;

    // A host Windhawk launched is a program no mod targets for its own sake,
    // so its mod is taken on what it asks of the host. A mod in a process it
    // launched itself is taken on its patterns, which name that program.
    if (isHostedMod) {
        if (auto hostLevel = ToolModProcess::GetCurrentHostLevel()) {
            // The levels are all that's left to ask: the host itself is where
            // the mod was taken for a tool mod. A host stands in for the one
            // level its file name is, and keeps the mod only while the levels
            // the mod names are the ones it was launched for. Dropping the mod
            // uninitializes it, which ends the host, and the settings change
            // which did so has the session manager launch a host at the level
            // the mod now names.
            unsigned int namedLevels =
                GetNamedHosts(ReadModProcessPatterns(config)).levels;
            unsigned int levelsAtLaunch =
                RecordHostedModLevelsAtLaunch(namedLevels);

            return namedLevels == levelsAtLaunch &&
                   (namedLevels & ToolModProcess::HostLevelBit(*hostLevel));
        }
    }

    // Being a tool mod costs a mod only its place in windhawk.exe; it stays an
    // ordinary mod in whatever else it targets.
    if (ToolModProcess::IsAppProcess() && GetToolModInfo(modName, config)) {
        return false;
    }

    auto patterns = ReadModProcessPatterns(config);

    // A host process belongs to the mod it hosts; what joins it there is every
    // mod which takes every process anyway.
    if (hostedModId && !isHostedMod &&
        !DoModPatternsIncludeEveryProcess(patterns)) {
        return false;
    }

    return DoModPatternsMatchProcess(patterns,
                                     wil::GetModuleFileName<std::wstring>());
}

// static
std::optional<Mod::ToolModLaunchInfo> Mod::GetToolModLaunchInfo(
    PCWSTR modName,
    const ResolvedConfigScope& resolvedScope) {
    ModConfigTrees config(modName, resolvedScope.scope);

    if (IsModDisabled(resolvedScope, config) ||
        !DoesModArchitectureMatch(config)) {
        return std::nullopt;
    }

    ToolModLaunchInfo launchInfo;
    auto info = GetToolModInfo(modName, config, &launchInfo.changeMarker);
    if (!info) {
        return std::nullopt;
    }

    launchInfo.info = *info;
    launchInfo.configScope = resolvedScope.scope;
    return launchInfo;
}

void Mod::SetStatus(PCWSTR status) {
    try {
        m_modStatusWriter.Set(status);
    } catch (const std::exception& e) {
        LOG(L"%S", e.what());
    }
}
