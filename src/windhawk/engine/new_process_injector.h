#pragma once

class NewProcessInjector {
   public:
    NewProcessInjector(HANDLE hSessionManagerProcess);
    ~NewProcessInjector();

    // Disable copying and moving to keep using the same counter variable.
    NewProcessInjector(const NewProcessInjector&) = delete;
    NewProcessInjector(NewProcessInjector&&) noexcept = delete;
    NewProcessInjector& operator=(const NewProcessInjector&) = delete;
    NewProcessInjector& operator=(NewProcessInjector&&) noexcept = delete;

   private:
    using CreateProcessInternalW_t =
        BOOL(WINAPI*)(HANDLE hUserToken,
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
                      PHANDLE hRestrictedUserToken);
    using NtCreateUserProcess_t = NTSTATUS(NTAPI*)(PHANDLE ProcessHandle,
                                                   PHANDLE ThreadHandle,
                                                   ACCESS_MASK ProcessAccess,
                                                   ACCESS_MASK ThreadAccess,
                                                   PVOID ProcessAttributes,
                                                   PVOID ThreadAttributes,
                                                   ULONG ProcessFlags,
                                                   ULONG ThreadFlags,
                                                   PVOID ProcessParameters,
                                                   PVOID CreateInfo,
                                                   PVOID AttributeList);

    bool HookCreateProcessInternalW(HMODULE hModule);
    bool HookNtCreateUserProcess();
    static BOOL WINAPI
    CreateProcessInternalW_Hook(HANDLE hUserToken,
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
                                PHANDLE hRestrictedUserToken);
    static NTSTATUS NTAPI NtCreateUserProcess_Hook(PHANDLE ProcessHandle,
                                                   PHANDLE ThreadHandle,
                                                   ACCESS_MASK ProcessAccess,
                                                   ACCESS_MASK ThreadAccess,
                                                   PVOID ProcessAttributes,
                                                   PVOID ThreadAttributes,
                                                   ULONG ProcessFlags,
                                                   ULONG ThreadFlags,
                                                   PVOID ProcessParameters,
                                                   PVOID CreateInfo,
                                                   PVOID AttributeList);
    void HandleCreatedProcess(LPPROCESS_INFORMATION lpProcessInformation);
    bool ShouldSkipNewProcess(std::wstring_view processImageName) const;
    bool ShouldAttachExemptThread(std::wstring_view processImageName) const;

    // Limited to a single instance at a time.
    static std::atomic<NewProcessInjector*> m_pThis;

    HANDLE m_sessionManagerProcess;
    CreateProcessInternalW_t m_originalCreateProcessInternalW = nullptr;
    NtCreateUserProcess_t m_originalNtCreateUserProcess = nullptr;
    // Non-null for a thread which is inside CreateProcessInternalW_Hook, if
    // CREATE_SUSPENDED was added by the hook and not requested by the caller.
    DWORD m_suspendedByHookTlsIndex = TLS_OUT_OF_INDEXES;
    std::atomic<int> m_hookProcCallCounter = 0;
    std::wstring m_includePattern;
    std::wstring m_excludePattern;
    std::wstring m_threadAttachExemptPattern;
};
