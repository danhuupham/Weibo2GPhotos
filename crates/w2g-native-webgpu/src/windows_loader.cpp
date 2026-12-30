// Only the WebGPU payload may satisfy the delayed Dawn import in the portable EXE.
// Restrict dependencies to System32; DXC is explicitly registered first. No PATH or CWD.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <delayimp.h>
#include <atomic>
#include <array>
#include <string>
#include <cstring>
#include <cwchar>

namespace {
std::atomic<HMODULE> verified_dawn{};

FARPROC WINAPI verified_hook(unsigned notification, PDelayLoadInfo info) {
  if (notification != dliNotePreLoadLibrary || _stricmp(info->szDll, "webgpu_dawn.dll") != 0)
    return nullptr;
  if (auto handle = verified_dawn.load(std::memory_order_acquire))
    return reinterpret_cast<FARPROC>(handle);
  // No fall-through to delayimp's unqualified LoadLibrary when the prerequisites
  // were not prepared. Inference must enter through prepare_runtime().
  ULONG_PTR details = reinterpret_cast<ULONG_PTR>(info);
  RaiseException(VcppException(ERROR_SEVERITY_ERROR, ERROR_MOD_NOT_FOUND),
                 EXCEPTION_NONCONTINUABLE, 1, &details);
  return nullptr;  // noncontinuable
}

// Debug/profile builds may have the exact same pinned Dawn already mapped from
// Cargo's deps directory. A Studio graphics backend may also be using the OS's DXC.
bool identical_files(const wchar_t* a, const wchar_t* b) {
  const auto open = [](const wchar_t* p) {
    return CreateFileW(p, GENERIC_READ, FILE_SHARE_READ, nullptr, OPEN_EXISTING,
                       FILE_ATTRIBUTE_NORMAL | FILE_FLAG_SEQUENTIAL_SCAN, nullptr);
  };
  HANDLE x = open(a), y = open(b);
  bool equal = x != INVALID_HANDLE_VALUE && y != INVALID_HANDLE_VALUE;
  LARGE_INTEGER sx{}, sy{};
  equal = equal && GetFileSizeEx(x, &sx) && GetFileSizeEx(y, &sy)
                && sx.QuadPart == sy.QuadPart;
  std::array<unsigned char, 16384> bx{}, by{};
  while (equal) {
    DWORD nx{}, ny{};
    equal = ReadFile(x, bx.data(), DWORD(bx.size()), &nx, nullptr)
         && ReadFile(y, by.data(), DWORD(by.size()), &ny, nullptr)
         && nx == ny && std::memcmp(bx.data(), by.data(), nx) == 0;
    if (nx == 0) break;
  }
  if (x != INVALID_HANDLE_VALUE) CloseHandle(x);
  if (y != INVALID_HANDLE_VALUE) CloseHandle(y);
  return equal;
}

DWORD load(const wchar_t* file, const wchar_t* name, bool allow_system_dxc, HMODULE& out) {
  if (GetModuleHandleExW(0, name, &out)) {
    std::array<wchar_t, 32768> path{};
    DWORD n = GetModuleFileNameW(out, path.data(), DWORD(path.size()));
    bool valid = n && n < path.size() && identical_files(path.data(), file);
    if (!valid && allow_system_dxc && n && n < path.size()) {
      wchar_t windows_system[MAX_PATH + 1]{};
      UINT length = GetSystemDirectoryW(windows_system, MAX_PATH);
      if (length && length < MAX_PATH) {
        std::wstring system_dxc(windows_system, length);
        system_dxc += L"\\dxcompiler.dll";
        valid = CompareStringOrdinal(system_dxc.c_str(), -1, path.data(), -1, TRUE) == CSTR_EQUAL;
      }
    }
    if (valid) return ERROR_SUCCESS;
    FreeLibrary(out);
    out = nullptr;
    return ERROR_ALREADY_EXISTS;
  }
  out = LoadLibraryExW(file, nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
  return out == nullptr ? GetLastError() : ERROR_SUCCESS;
}
}  // namespace

extern "C" const PfnDliHook __pfnDliNotifyHook2 = verified_hook;
// An explicit /INCLUDE root preserves the hook even for an LTO/dead-stripped host.
extern "C" const PfnDliHook w2g_webgpu_delay_guard = verified_hook;
extern "C" DWORD w2g_load_verified_dawn(const wchar_t* dxc, const wchar_t* dawn) {
  HMODULE compiler{}, runtime{};
  if (DWORD error = load(dxc, L"dxcompiler.dll", true, compiler)) return error;
  if (DWORD error = load(dawn, L"webgpu_dawn.dll", false, runtime)) {
    FreeLibrary(compiler);
    return error;
  }
  verified_dawn.store(runtime, std::memory_order_release);
  return ERROR_SUCCESS;
}
