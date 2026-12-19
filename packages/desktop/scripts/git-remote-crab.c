// Windows installers cannot rely on permission to create executable symlinks.
// Select the sibling CLI by absolute path, leaving Git's argv[0] and protocol
// pipes intact so the CLI dispatches exactly as it does via a POSIX link.
#include <windows.h>
#include <stdio.h>
#include <wchar.h>

int main(void) {
    wchar_t path[32768];
    DWORD length = GetModuleFileNameW(NULL, path, ARRAYSIZE(path));
    if (!length || length >= ARRAYSIZE(path)) return 1;
    wchar_t *name = wcsrchr(path, L'\\');
    if (!name || wcslen(name + 1) < wcslen(L"crab.exe")) return 1;
    wcscpy(name + 1, L"crab.exe");

    STARTUPINFOW startup = {0};
    startup.cb = sizeof(startup);
    PROCESS_INFORMATION child;
    if (!CreateProcessW(path, GetCommandLineW(), NULL, NULL, TRUE, 0, NULL, NULL, &startup, &child)) {
        fprintf(stderr, "git-remote-crab: cannot start crab.exe (Windows error %lu)\n", GetLastError());
        return 1;
    }
    CloseHandle(child.hThread);
    DWORD code = 1;
    if (WaitForSingleObject(child.hProcess, INFINITE) == WAIT_OBJECT_0) {
        GetExitCodeProcess(child.hProcess, &code);
    }
    CloseHandle(child.hProcess);
    return (int)code;
}
