#include "stdafx.h"

#include "dll_inject.h"
#include "functions.h"
#include "logger.h"
#include "new_process_injector.h"
#include "object_security.h"
#include "path_matching.h"
#include "process_lists.h"
#include "session_private_namespace.h"
#include "storage_manager.h"

// This static pointer is used in the hook procedure.
// As a result, only one instance of the class can be used at any given time.

// static
std::atomic<NewProcessInjector*> NewProcessInjector::m_pThis;

namespace {

// From phnt (ntpsapi.h).
constexpr ULONG kProcessCreateFlagsCreateSuspended = 0x00000200;
constexpr ULONG kThreadCreateFlagsCreateSuspended = 0x00000001;

HANDLE CreateProcessInitAPCMutex(HANDLE sessionManagerProcess,
                                 DWORD processId,
                                 BOOL initialOwner) {
    DWORD dwSessionManagerProcessId = GetProcessId(sessionManagerProcess);
    THROW_LAST_ERROR_IF(dwSessionManagerProcessId == 0);

    WCHAR szMutexName[SessionPrivateNamespace::kPrivateNamespaceMaxLen +
                      sizeof("\\ProcessInitAPCMutex-pid=1234567890")];
    int mutexNamePos = SessionPrivateNamespace::MakeName(
        szMutexName, dwSessionManagerProcessId);
    swprintf_s(szMutexName + mutexNamePos,
               ARRAYSIZE(szMutexName) - mutexNamePos,
               L"\\ProcessInitAPCMutex-pid=%u", processId);

    // The mutex is only waited on and released across the trust boundary, so
    // grant just those rights, not full control, to the sandboxed target
    // processes that open it by name. CreateMutexEx requests the same reduced
    // access.
    constexpr ACCESS_MASK kMutexAccess = SYNCHRONIZE | MUTEX_MODIFY_STATE;

    wil::unique_hlocal secDesc;
    THROW_IF_WIN32_BOOL_FALSE(Functions::BuildSharedObjectSecurityDescriptor(
        kMutexAccess, &secDesc, nullptr));

    SECURITY_ATTRIBUTES secAttr = {sizeof(SECURITY_ATTRIBUTES)};
    secAttr.lpSecurityDescriptor = secDesc.get();
    secAttr.bInheritHandle = FALSE;

    wil::unique_mutex_nothrow mutex(CreateMutexEx(
        &secAttr, szMutexName, initialOwner ? CREATE_MUTEX_INITIAL_OWNER : 0,
        kMutexAccess));
    THROW_LAST_ERROR_IF_NULL(mutex);

    return mutex.release();
}

}  // namespace

NewProcessInjector::NewProcessInjector(HANDLE hSessionManagerProcess)
    : m_sessionManagerProcess(hSessionManagerProcess) {
    NewProcessInjector* pNullptr = nullptr;
    if (!m_pThis.compare_exchange_strong(pNullptr, this)) {
        throw std::logic_error(
            "Only one instance is supported at any given time");
    }

    bool createProcessInternalWHooked = false;

    // Try kernelbase.dll first.
    HMODULE hKernelBase = GetModuleHandle(L"kernelbase.dll");
    if (hKernelBase) {
        createProcessInternalWHooked = HookCreateProcessInternalW(hKernelBase);
    }

    if (!createProcessInternalWHooked) {
        // Try kernel32.dll next.
        HMODULE hKernel32 = GetModuleHandle(L"kernel32.dll");
        if (hKernel32) {
            createProcessInternalWHooked =
                HookCreateProcessInternalW(hKernel32);
        }
    }

    if (!createProcessInternalWHooked) {
        LOG(L"Failed to hook CreateProcessInternalW");
    }

    auto settings = StorageManager::GetInstance().GetAppConfig(L"Settings");
    m_includePattern = settings->GetString(L"Include").value_or(L"");
    m_excludePattern = settings->GetString(L"Exclude").value_or(L"");
    m_threadAttachExemptPattern =
        settings->GetString(L"ThreadAttachExempt").value_or(L"");

    if (!settings->GetInt(L"InjectIntoCriticalProcesses").value_or(0)) {
        if (!m_excludePattern.empty()) {
            m_excludePattern += L'|';
        }

        m_excludePattern += ProcessLists::kCriticalProcesses;
    }

    if (!settings->GetInt(L"InjectIntoIncompatiblePrograms").value_or(0)) {
        if (!m_excludePattern.empty()) {
            m_excludePattern += L'|';
        }

        m_excludePattern += ProcessLists::kIncompatiblePrograms;
    }

    if (!settings->GetInt(L"InjectIntoGames").value_or(0)) {
        if (!m_excludePattern.empty()) {
            m_excludePattern += L'|';
        }

        m_excludePattern += ProcessLists::kGames;
    }

    // Must be last, so that the TLS index isn't leaked if an exception is
    // thrown above.
    if (createProcessInternalWHooked && !HookNtCreateUserProcess()) {
        LOG(L"Failed to hook NtCreateUserProcess");
    }
}

NewProcessInjector::~NewProcessInjector() {
    while (m_hookProcCallCounter > 0) {
        Sleep(10);
    }

    NewProcessInjector* pThis = this;
    if (!m_pThis.compare_exchange_strong(pThis, nullptr)) {
        LOG(L"compare_exchange_strong() failed, something is very wrong");
    }

    if (m_suspendedByHookTlsIndex != TLS_OUT_OF_INDEXES) {
        TlsFree(m_suspendedByHookTlsIndex);
    }
}

bool NewProcessInjector::HookCreateProcessInternalW(HMODULE hModule) {
    CreateProcessInternalW_t pCreateProcessInternalW =
        reinterpret_cast<CreateProcessInternalW_t>(
            GetProcAddress(hModule, "CreateProcessInternalW"));
    if (!pCreateProcessInternalW) {
        return false;
    }

#ifdef WH_HOOKING_ENGINE_MINHOOK
    MH_STATUS status = MH_CreateHook(
        pCreateProcessInternalW, CreateProcessInternalW_Hook,
        reinterpret_cast<void**>(&m_originalCreateProcessInternalW));
    if (status != MH_OK) {
        return false;
    }

    status = MH_QueueEnableHook(pCreateProcessInternalW);
    if (status != MH_OK) {
        LOG(L"MH_QueueEnableHook failed with %d", status);
        // Don't leave a created but unenabled hook behind. Removing it frees
        // the trampoline that m_originalCreateProcessInternalW points to.
        MH_RemoveHook(pCreateProcessInternalW);
        m_originalCreateProcessInternalW = nullptr;
        return false;
    }

    return true;
#elif WH_HOOKING_ENGINE == WH_HOOKING_ENGINE_NONE
    // For testing without a hooking engine.
    return false;
#else
#error "Unsupported hooking engine"
#endif  // WH_HOOKING_ENGINE
}

// The CreateProcessInternalW hook adds CREATE_SUSPENDED to be able to inject
// before the new process starts running. Normally, when a process isn't created
// with CREATE_SUSPENDED, CreateProcessInternalW passes
// PROCESS_CREATE_FLAGS_CREATE_SUSPENDED to NtCreateUserProcess, and the kernel
// terminates the new process if its creator is terminated before resuming it.
// When CREATE_SUSPENDED is used, the flag isn't passed, and the new process
// stays suspended forever in such case. This hook adds the flag back.
bool NewProcessInjector::HookNtCreateUserProcess() {
    HMODULE hNtdll = GetModuleHandle(L"ntdll.dll");
    if (!hNtdll) {
        return false;
    }

    NtCreateUserProcess_t pNtCreateUserProcess =
        reinterpret_cast<NtCreateUserProcess_t>(
            GetProcAddress(hNtdll, "NtCreateUserProcess"));
    if (!pNtCreateUserProcess) {
        return false;
    }

    m_suspendedByHookTlsIndex = TlsAlloc();
    if (m_suspendedByHookTlsIndex == TLS_OUT_OF_INDEXES) {
        return false;
    }

#ifdef WH_HOOKING_ENGINE_MINHOOK
    MH_STATUS status =
        MH_CreateHook(pNtCreateUserProcess, NtCreateUserProcess_Hook,
                      reinterpret_cast<void**>(&m_originalNtCreateUserProcess));
    if (status != MH_OK) {
        return false;
    }

    status = MH_QueueEnableHook(pNtCreateUserProcess);
    if (status != MH_OK) {
        LOG(L"MH_QueueEnableHook failed with %d", status);
        MH_RemoveHook(pNtCreateUserProcess);
        m_originalNtCreateUserProcess = nullptr;
        return false;
    }

    return true;
#elif WH_HOOKING_ENGINE == WH_HOOKING_ENGINE_NONE
    // For testing without a hooking engine.
    return false;
#else
#error "Unsupported hooking engine"
#endif  // WH_HOOKING_ENGINE
}

// static
BOOL WINAPI NewProcessInjector::CreateProcessInternalW_Hook(
    HANDLE hUserToken,
    LPCWSTR lpApplicationName,
    LPWSTR lpCommandLine,
    LPSECURITY_ATTRIBUTES lpProcessAttributes,
    LPSECURITY_ATTRIBUTES lpThreadAttributes,
    BOOL bInheritHandles,
    DWORD dwCreationFlags,
    LPVOID lpEnvironment,
    LPCWSTR lpCurrentDirectory,
    LPSTARTUPINFOW lpStartupInfo,
    LPPROCESS_INFORMATION lpProcessInformation,
    PHANDLE hRestrictedUserToken) {
    NewProcessInjector* pThis = m_pThis;

    ++(pThis->m_hookProcCallCounter);

    BOOL bRet;

    // CreateProcessInternalW can be called recursively, restore the previous
    // value when done.
    DWORD dwTlsIndex = pThis->m_suspendedByHookTlsIndex;
    LPVOID pPrevSuspendedByHook = nullptr;
    if (dwTlsIndex != TLS_OUT_OF_INDEXES) {
        DWORD dwError = GetLastError();
        pPrevSuspendedByHook = TlsGetValue(dwTlsIndex);
        SetLastError(dwError);
        TlsSetValue(dwTlsIndex,
                    (dwCreationFlags & CREATE_SUSPENDED) ? nullptr : pThis);
    }

    __try {
        DWORD dwNewCreationFlags = dwCreationFlags | CREATE_SUSPENDED;

        bRet = pThis->m_originalCreateProcessInternalW(
            hUserToken, lpApplicationName, lpCommandLine, lpProcessAttributes,
            lpThreadAttributes, bInheritHandles, dwNewCreationFlags,
            lpEnvironment, lpCurrentDirectory, lpStartupInfo,
            lpProcessInformation, hRestrictedUserToken);

        DWORD dwError = GetLastError();

        if (bRet) {
            pThis->HandleCreatedProcess(lpProcessInformation);

            if (!(dwCreationFlags & CREATE_SUSPENDED)) {
                ResumeThread(lpProcessInformation->hThread);
            }

            VERBOSE(
                L"New process %u from CreateProcessInternalW(\"%s\", \"%s\")",
                lpProcessInformation->dwProcessId,
                lpApplicationName ? lpApplicationName : L"(NULL)",
                lpCommandLine ? lpCommandLine : L"(NULL)");
        }

        SetLastError(dwError);
    } __finally {
        if (dwTlsIndex != TLS_OUT_OF_INDEXES) {
            TlsSetValue(dwTlsIndex, pPrevSuspendedByHook);
        }

        --(pThis->m_hookProcCallCounter);
    }

    return bRet;
}

// static
NTSTATUS NTAPI
NewProcessInjector::NtCreateUserProcess_Hook(PHANDLE ProcessHandle,
                                             PHANDLE ThreadHandle,
                                             ACCESS_MASK ProcessAccess,
                                             ACCESS_MASK ThreadAccess,
                                             PVOID ProcessAttributes,
                                             PVOID ThreadAttributes,
                                             ULONG ProcessFlags,
                                             ULONG ThreadFlags,
                                             PVOID ProcessParameters,
                                             PVOID CreateInfo,
                                             PVOID AttributeList) {
    NewProcessInjector* pThis = m_pThis;

    ++(pThis->m_hookProcCallCounter);

    NTSTATUS status;

    __try {
        if (ThreadFlags & kThreadCreateFlagsCreateSuspended) {
            DWORD dwError = GetLastError();
            if (TlsGetValue(pThis->m_suspendedByHookTlsIndex)) {
                ProcessFlags |= kProcessCreateFlagsCreateSuspended;
            }
            SetLastError(dwError);
        }

        status = pThis->m_originalNtCreateUserProcess(
            ProcessHandle, ThreadHandle, ProcessAccess, ThreadAccess,
            ProcessAttributes, ThreadAttributes, ProcessFlags, ThreadFlags,
            ProcessParameters, CreateInfo, AttributeList);
    } __finally {
        --(pThis->m_hookProcCallCounter);
    }

    return status;
}

void NewProcessInjector::HandleCreatedProcess(
    LPPROCESS_INFORMATION lpProcessInformation) {
    try {
        auto processImageName = wil::QueryFullProcessImageName<std::wstring>(
            lpProcessInformation->hProcess);

        if (ShouldSkipNewProcess(processImageName)) {
            VERBOSE(L"Skipping excluded process %u",
                    lpProcessInformation->dwProcessId);
            return;
        }

        if (Functions::IsProcessBlockingNonMicrosoftBinaries(
                lpProcessInformation->hProcess)) {
            VERBOSE(
                L"Skipping process %u, it only allows Microsoft-signed "
                L"images",
                lpProcessInformation->dwProcessId);
            return;
        }

        bool threadAttachExempt = ShouldAttachExemptThread(processImageName);

        wil::unique_mutex_nothrow mutex(CreateProcessInitAPCMutex(
            m_sessionManagerProcess, lpProcessInformation->dwProcessId, FALSE));
        if (GetLastError() == ERROR_ALREADY_EXISTS) {
            // Make sure the main thread doesn't begin execution before the
            // APC is queued.
            THROW_LAST_ERROR_IF(WaitForSingleObject(mutex.get(), INFINITE) ==
                                WAIT_FAILED);
            ReleaseMutex(mutex.get());
            return;
        }

        DllInject::DllInject(
            lpProcessInformation->hProcess, lpProcessInformation->hThread,
            m_sessionManagerProcess, mutex.get(), threadAttachExempt);
        VERBOSE(L"DllInject succeeded for new process %u",
                lpProcessInformation->dwProcessId);
    } catch (const std::exception& e) {
        LOG(L"Error for new process %u: %S", lpProcessInformation->dwProcessId,
            e.what());
    }
}

bool NewProcessInjector::ShouldSkipNewProcess(
    std::wstring_view processImageName) const {
    return Functions::DoesPathMatchPattern(processImageName,
                                           m_excludePattern) &&
           !Functions::DoesPathMatchPattern(processImageName, m_includePattern);
}

bool NewProcessInjector::ShouldAttachExemptThread(
    std::wstring_view processImageName) const {
    return Functions::DoesPathMatchPattern(processImageName,
                                           m_threadAttachExemptPattern);
}
