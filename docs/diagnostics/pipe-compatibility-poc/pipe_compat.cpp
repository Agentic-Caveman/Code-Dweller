// Controlled compatibility experiment; not loaded by production execution.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <aclapi.h>
#include <sddl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>
#include <winternl.h>
#include <string>
#include <vector>
#include "detours.h"

static BYTE workspace[SECURITY_MAX_SID_SIZE];
static char dll_path[MAX_PATH];
static thread_local bool inside = false;
static thread_local bool native_inside = false;
static bool trace_enabled = false;
static bool native_repair = false;
static bool section_trace = false;
static bool section_repair = false;
static bool partition_user_shared = false;
static wchar_t account_sid_text[128] = {};
static wchar_t workspace_sid_text[128] = {};
using NativePipe = NTSTATUS (NTAPI*)(PHANDLE, ULONG, POBJECT_ATTRIBUTES, PIO_STATUS_BLOCK,
    ULONG, ULONG, ULONG, ULONG, ULONG, ULONG, ULONG, ULONG, ULONG, PLARGE_INTEGER);
using NativeOpen = NTSTATUS (NTAPI*)(PHANDLE, ACCESS_MASK, POBJECT_ATTRIBUTES, PIO_STATUS_BLOCK, ULONG, ULONG);
using NativeFile = NTSTATUS (NTAPI*)(PHANDLE, ACCESS_MASK, POBJECT_ATTRIBUTES, PIO_STATUS_BLOCK, PLARGE_INTEGER, ULONG, ULONG, ULONG, ULONG, PVOID, ULONG);
using NativeSection = NTSTATUS (NTAPI*)(PHANDLE, ACCESS_MASK, POBJECT_ATTRIBUTES, PLARGE_INTEGER, ULONG, ULONG, HANDLE);
using NativeOpenSection = NTSTATUS (NTAPI*)(PHANDLE, ACCESS_MASK, POBJECT_ATTRIBUTES);
using QueryObject = NTSTATUS (NTAPI*)(HANDLE, OBJECT_INFORMATION_CLASS, PVOID, ULONG, PULONG);
static NativePipe native_pipe = nullptr;
static NativeOpen native_open = nullptr;
static NativeFile native_file = nullptr;
static NativeSection native_section = nullptr;
static NativeOpenSection native_open_section = nullptr;
static QueryObject query_object = nullptr;
static HANDLE repair(HANDLE pipe);
static decltype(&CreateNamedPipeW) pipe_w = CreateNamedPipeW;
static decltype(&CreateNamedPipeA) pipe_a = CreateNamedPipeA;
static decltype(&CreateProcessW) process_w = CreateProcessW;
static decltype(&CreateProcessA) process_a = CreateProcessA;

static std::wstring object_name(HANDLE handle, bool* queried = nullptr) {
    if (queried) *queried = false;
    BYTE buffer[4096]; ULONG needed = 0;
    if (!handle || !query_object || query_object(handle, static_cast<OBJECT_INFORMATION_CLASS>(1), buffer, sizeof(buffer), &needed) < 0) return {};
    if (queried) *queried = true;
    auto name = reinterpret_cast<UNICODE_STRING*>(buffer);
    if (!name->Buffer || name->Length > sizeof(buffer) - sizeof(UNICODE_STRING)) return {};
    return std::wstring(name->Buffer, name->Length / sizeof(wchar_t));
}

static std::wstring pipe_object_path(POBJECT_ATTRIBUTES attr) {
    if (!attr || !attr->ObjectName || !attr->ObjectName->Buffer) return {};
    std::wstring name(attr->ObjectName->Buffer, attr->ObjectName->Length / sizeof(wchar_t));
    if (attr->RootDirectory) {
        auto root = object_name(attr->RootDirectory);
        if (!root.empty() && root.back() == L'\\') root.pop_back();
        if (_wcsicmp(root.c_str(), L"\\Device\\NamedPipe") != 0) return {};
        if (name.empty() || name.find(L'\\') != std::wstring::npos || name.find(L'/') != std::wstring::npos) return {};
        return root + L"\\" + name;
    }
    if (_wcsnicmp(name.c_str(), L"\\Device\\NamedPipe\\", 18) == 0
        || _wcsnicmp(name.c_str(), L"\\??\\pipe\\", 9) == 0) return name;
    return {};
}

static void trace_line(const char* api, ULONG access, ULONG disposition, NTSTATUS status,
    PIO_STATUS_BLOCK io, POBJECT_ATTRIBUTES attr, HANDLE pipe, bool win32) {
    if (!trace_enabled) return;
    auto name = pipe_object_path(attr);
    if (name.empty() && attr && attr->RootDirectory) {
        auto root = object_name(attr->RootDirectory);
        if (_wcsnicmp(root.c_str(), L"\\Device\\NamedPipe\\", 18) == 0) name = root + L" [relative/unnamed]";
    }
    if (name.empty() && strcmp(api, "NtCreateNamedPipeFile") == 0 && attr && attr->ObjectName && attr->ObjectName->Buffer)
        name.assign(attr->ObjectName->Buffer, attr->ObjectName->Length / sizeof(wchar_t));
    if (name.empty() && strcmp(api, "NtCreateNamedPipeFile") == 0) name = L"<unverified-or-unnamed>";
    if (name.empty()) return;
    DWORD saved = GetLastError();
    PSECURITY_DESCRIPTOR descriptor = nullptr;
    LPWSTR sddl = nullptr;
    DWORD query = pipe ? GetSecurityInfo(pipe, SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION,
        nullptr, nullptr, nullptr, nullptr, &descriptor) : ERROR_INVALID_HANDLE;
    PSECURITY_DESCRIPTOR supplied = attr->SecurityDescriptor;
    if ((descriptor || supplied)) ConvertSecurityDescriptorToStringSecurityDescriptorW(
        descriptor ? descriptor : supplied, 1, DACL_SECURITY_INFORMATION, &sddl, nullptr);
    char line[4096];
    int length = _snprintf_s(line, sizeof(line), _TRUNCATE,
        "PIPE_TRACE pid=%lu api=%s access=%08lx disposition=%lu status=%08lx info=%llu win32=%d root=%p root_name=%ls name=%ls sd_query=%lu sd=%ls\n",
        GetCurrentProcessId(), api, access, disposition, static_cast<ULONG>(status),
        io && status >= 0 ? static_cast<unsigned long long>(io->Information) : 0, win32,
        attr->RootDirectory, object_name(attr->RootDirectory).c_str(), name.c_str(), query, sddl ? sddl : L"<none>");
    if (length > 0) { DWORD written; WriteFile(GetStdHandle(STD_ERROR_HANDLE), line, length, &written, nullptr); }
    if (sddl) LocalFree(sddl);
    if (descriptor) LocalFree(descriptor);
    SetLastError(saved);
}

static NTSTATUS NTAPI traced_native_pipe(PHANDLE file, ULONG access, POBJECT_ATTRIBUTES attr, PIO_STATUS_BLOCK io,
    ULONG share, ULONG disposition, ULONG options, ULONG type, ULONG read, ULONG completion,
    ULONG instances, ULONG inbound, ULONG outbound, PLARGE_INTEGER timeout) {
    if (native_repair && !native_inside && attr && attr->Length == sizeof(OBJECT_ATTRIBUTES)
        && (disposition == 2 || disposition == 3)) {
        OBJECT_ATTRIBUTES frozen = *attr;
        HANDLE root = nullptr;
        if (attr->RootDirectory && !DuplicateHandle(GetCurrentProcess(), attr->RootDirectory,
            GetCurrentProcess(), &root, 0, FALSE, DUPLICATE_SAME_ACCESS))
            return static_cast<NTSTATUS>(0xc0000022);
        frozen.RootDirectory = root;
        auto path = pipe_object_path(&frozen);
        auto root_path = object_name(root);
        if (!root_path.empty() && root_path.back() == L'\\') root_path.pop_back();
        bool unnamed = root && _wcsicmp(root_path.c_str(), L"\\Device\\NamedPipe") == 0
            && (!attr->ObjectName || attr->ObjectName->Length == 0) && disposition == 2;
        // Freeze local NPFS names and directory handles; verify the returned object before repair.
        size_t prefix = _wcsnicmp(path.c_str(), L"\\Device\\NamedPipe\\", 18) == 0 ? 18 : 9;
        auto leaf = path.size() > prefix ? path.substr(prefix) : std::wstring();
        bool local = !leaf.empty() && leaf.find_first_of(L"/:") == std::wstring::npos;
        for (size_t begin = 0; local && begin <= leaf.size();) {
            size_t end = leaf.find(L'\\', begin);
            auto part = leaf.substr(begin, end == std::wstring::npos ? end : end - begin);
            if (part.empty() || part == L"." || part == L"..") local = false;
            if (end == std::wstring::npos) break;
            begin = end + 1;
        }
        if (local || unnamed) {
            std::wstring name;
            if (attr->ObjectName && attr->ObjectName->Length)
                name.assign(attr->ObjectName->Buffer, attr->ObjectName->Length / sizeof(wchar_t));
            UNICODE_STRING stable = {static_cast<USHORT>(name.size() * sizeof(wchar_t)),
                static_cast<USHORT>(name.size() * sizeof(wchar_t)), name.data()};
            if (attr->ObjectName) frozen.ObjectName = &stable;
            native_inside = true;
            NTSTATUS status = native_pipe(file, access | WRITE_DAC | READ_CONTROL, &frozen, io, share,
                2, options, type, read, completion, instances, inbound, outbound, timeout);
            trace_line("NtCreateNamedPipeFile", access, 2, status, io, &frozen, status >= 0 ? *file : nullptr, inside);
            if (status >= 0) {
                DWORD flags = 0;
                bool queried = false;
                auto actual = object_name(*file, &queried);
                DWORD file_type = GetFileType(*file);
                BOOL pipe_info = GetNamedPipeInfo(*file, &flags, nullptr, nullptr, nullptr);
                bool fresh = io->Information == 2 && file_type == FILE_TYPE_PIPE
                    && pipe_info && (flags & PIPE_SERVER_END)
                    && (unnamed || (queried && _wcsnicmp(actual.c_str(), L"\\Device\\NamedPipe\\", 18) == 0
                        && actual.size() > 18 && _wcsicmp(actual.substr(18).c_str(), leaf.c_str()) == 0));
                HANDLE result = fresh ? repair(*file) : INVALID_HANDLE_VALUE;
                if (!fresh && trace_enabled) fprintf(stderr, "PIPE_VERIFY_FAILED pid=%lu unnamed=%d type=%lu pipeinfo=%d flags=%lx error=%lu actual=%ls\n",
                    GetCurrentProcessId(), unnamed, file_type, pipe_info, flags, GetLastError(), actual.c_str());
                if (!fresh) CloseHandle(*file);
                if (result != INVALID_HANDLE_VALUE) {
                    HANDLE reduced = nullptr;
                    if (DuplicateHandle(GetCurrentProcess(), result, GetCurrentProcess(), &reduced,
                        access, (attr->Attributes & 2) != 0, 0)) {
                        CloseHandle(result); *file = reduced;
                        trace_line("NtPipeRepaired", access, 2, status, io, &frozen, reduced, inside);
                    } else { CloseHandle(result); result = INVALID_HANDLE_VALUE; }
                }
                if (result == INVALID_HANDLE_VALUE) {
                    *file = nullptr; status = static_cast<NTSTATUS>(0xc0000022);
                    io->Status = status; io->Information = 0;
                }
            } else if (disposition == 3) {
                // An existing instance receives the caller's original operation, never a repair.
                status = native_pipe(file, access, &frozen, io, share, disposition, options,
                    type, read, completion, instances, inbound, outbound, timeout);
            }
            native_inside = false;
            if (root) CloseHandle(root);
            return status;
        }
        if (root) CloseHandle(root);
    }
    NTSTATUS status = native_pipe(file, access, attr, io, share, disposition, options, type, read, completion, instances, inbound, outbound, timeout);
    if (!native_inside) {
        native_inside = true;
        trace_line("NtCreateNamedPipeFile", access, disposition, status, io, attr, status >= 0 ? *file : nullptr, inside);
        native_inside = false;
    }
    return status;
}

static NTSTATUS NTAPI traced_native_open(PHANDLE file, ACCESS_MASK access, POBJECT_ATTRIBUTES attr,
    PIO_STATUS_BLOCK io, ULONG share, ULONG options) {
    NTSTATUS status = native_open(file, access, attr, io, share, options);
    if (!native_inside) {
        native_inside = true;
        trace_line("NtOpenFile", access, 0, status, io, attr, status >= 0 ? *file : nullptr, inside);
        native_inside = false;
    }
    return status;
}

static NTSTATUS NTAPI traced_native_file(PHANDLE file, ACCESS_MASK access, POBJECT_ATTRIBUTES attr,
    PIO_STATUS_BLOCK io, PLARGE_INTEGER size, ULONG attributes, ULONG share, ULONG disposition, ULONG options, PVOID ea, ULONG ea_size) {
    NTSTATUS status = native_file(file, access, attr, io, size, attributes, share, disposition, options, ea, ea_size);
    if (!native_inside) {
        native_inside = true;
        trace_line("NtCreateFile", access, disposition, status, io, attr, status >= 0 ? *file : nullptr, inside);
        native_inside = false;
    }
    return status;
}

static bool restricted_section_subject() {
    BOOL in_job = FALSE;
    if (!IsProcessInJob(GetCurrentProcess(), nullptr, &in_job) || !in_job) return false;
    HANDLE token = nullptr;
    if (!OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, TRUE, &token)) {
        if (GetLastError() != ERROR_NO_TOKEN || !OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) return false;
    }
    DWORD needed = 0;
    GetTokenInformation(token, TokenRestrictedSids, nullptr, 0, &needed);
    std::vector<BYTE> data(needed);
    bool found = false;
    if (needed && IsTokenRestricted(token) && GetTokenInformation(token, TokenRestrictedSids, data.data(), needed, &needed)) {
        auto groups = reinterpret_cast<TOKEN_GROUPS*>(data.data());
        for (DWORD i = 0; i < groups->GroupCount; ++i) found = found || EqualSid(workspace, groups->Groups[i].Sid);
    }
    CloseHandle(token);
    return found;
}

// The runtime's shared id is compiled in as "<dll identifier>S<shared data>"
// (winsup/cygwin/scripts/mkvers.sh). The same expression initializes both
// cygwin_version.shared_id and the "shared id:" line of the version blob, and
// CW_GETVERSIONINFO returns that blob. Unlike CW_GET_INSTKEY, which dereferences
// cygheap before it exists and fail-fast crashed the target, this call has no
// initialization dependencies and only returns a pointer to constant data.
static bool runtime_shared_id(std::wstring& id) {
    HMODULE msys = GetModuleHandleW(L"msys-2.0.dll");
    if (!msys) return false;
    using cygwin_internal_fn = uintptr_t (*)(int, ...);
    auto cygwin_internal = reinterpret_cast<cygwin_internal_fn>(
        GetProcAddress(msys, "cygwin_internal"));
    if (!cygwin_internal) return false;
    const char* blob = reinterpret_cast<const char*>(cygwin_internal(6 /* CW_GETVERSIONINFO */));
    if (!blob) return false;
    constexpr char marker[] = " shared id: ";
    constexpr size_t marker_length = sizeof(marker) - 1;
    const char* value = nullptr;
    for (const char* line = blob; *line && !value; ) {
        const char* end = line;
        while (*end && *end != '\n') ++end;
        for (const char* at = line; at + marker_length <= end; ++at) {
            if (memcmp(at, marker, marker_length) == 0) { value = at + marker_length; break; }
        }
        line = *end ? end + 1 : end;
    }
    if (!value) return false;
    const char* end = value;
    while (*end && *end != '\n' && *end != '\r') ++end;
    const size_t length = static_cast<size_t>(end - value);
    if (!length || length > 100) return false;
    std::wstring candidate;
    candidate.reserve(length);
    for (size_t i = 0; i < length; ++i) {
        const unsigned char c = static_cast<unsigned char>(value[i]);
        if (c < 0x20 || c > 0x7e || c == '\\') return false;
        candidate.push_back(static_cast<wchar_t>(c));
    }
    id.swap(candidate);
    return true;
}

// Derive the runtime's shared parent directory from the loaded MSYS DLL.
// msys-2.0.dll hashes its own final path (winsup/cygwin/mm/cygheap.cc,
// init_installation_root) and formats the 64-bit result as 16 hex digits.
// The shared-id prefix is read from that same runtime, never assumed.
static bool msys_shared_root(std::wstring& root) {
    static std::wstring cached;
    if (!cached.empty()) { root = cached; return true; }
    std::wstring shared_id;
    if (!runtime_shared_id(shared_id)) return false;
    HMODULE msys = GetModuleHandleW(L"msys-2.0.dll");
    if (!msys) return false;
    std::vector<wchar_t> path(32768);
    DWORD length = GetModuleFileNameW(msys, path.data(), static_cast<DWORD>(path.size()));
    if (!length || length >= path.size()) return false;
    HANDLE file = CreateFileW(path.data(), GENERIC_READ,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, nullptr, OPEN_EXISTING, 0, nullptr);
    if (file != INVALID_HANDLE_VALUE) {
        std::vector<wchar_t> final_path(32768);
        DWORD final_length = GetFinalPathNameByHandleW(file, final_path.data(),
            static_cast<DWORD>(final_path.size()), FILE_NAME_NORMALIZED);
        CloseHandle(file);
        if (final_length && final_length < final_path.size())
            path.assign(final_path.begin(), final_path.begin() + final_length);
        else
            path.resize(length);
    } else {
        path.resize(length);
    }
    std::wstring normalized(path.begin(), path.end());
    if (normalized.size() >= 2 && normalized[0] == L'\\' && normalized[1] == L'\\') {
        if (normalized.size() >= 4 && normalized[2] == L'?' && normalized[3] == L'\\') {
            normalized[1] = L'?';
        } else {
            normalized = L"\\??\\UNC" + normalized.substr(1);
        }
    } else {
        normalized = L"\\??\\" + normalized;
    }
    auto upcase = reinterpret_cast<WCHAR (NTAPI*)(WCHAR)>(
        GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "RtlUpcaseUnicodeChar"));
    if (!upcase) return false;
    uint64_t hash = 0;
    for (wchar_t c : normalized)
        hash = static_cast<uint64_t>(upcase(c)) + (hash << 6) + (hash << 16) - hash;
    wchar_t key[32] = {};
    swprintf_s(key, L"%016llx", static_cast<unsigned long long>(hash));
    cached = L"\\BaseNamedObjects\\" + shared_id + L"-" + std::wstring(key);
    if (section_trace) fprintf(stderr, "MSYS_SHARED_ID id=%ls source=cygwin_internal\n", shared_id.c_str());
    root = cached;
    return true;
}

// Recognize the user-shared section by its exact runtime installation path.
// Both root-relative and fully-qualified ObjectName forms are supported; the
// caller never modifies an existing object, it redirects the lookup to a
// workspace-qualified sibling.
static bool partition_section_name(POBJECT_ATTRIBUTES attr, std::wstring& original, std::wstring& partitioned) {
    if (!partition_user_shared || !account_sid_text[0] || !workspace_sid_text[0]
        || !attr || !attr->ObjectName || !attr->ObjectName->Buffer
        || !restricted_section_subject()) return false;
    std::wstring msys_root;
    if (!msys_shared_root(msys_root)) return false;
    std::wstring name(attr->ObjectName->Buffer, attr->ObjectName->Length / sizeof(wchar_t));
    std::wstring leaf;
    if (attr->RootDirectory) {
        if (_wcsicmp(object_name(attr->RootDirectory).c_str(), msys_root.c_str()) != 0) return false;
        leaf = name;
    } else if (name.size() > msys_root.size()
        && _wcsnicmp(name.c_str(), msys_root.c_str(), msys_root.size()) == 0
        && name[msys_root.size()] == L'\\') {
        leaf = name.substr(msys_root.size() + 1);
    } else {
        return false;
    }
    if (leaf != std::wstring(account_sid_text) + L".1") return false;
    original = name;
    partitioned = name + L"." + workspace_sid_text;
    return true;
}

// A descriptor copy retains owner, group, SACL and control bits; only its DACL
// changes. The workspace SID receives exactly the minimum section rights.
static bool add_workspace_ace(PSECURITY_DESCRIPTOR original, SECURITY_DESCRIPTOR& absolute,
    std::vector<BYTE>& dacl_bytes, std::vector<BYTE>& sacl_bytes,
    std::vector<BYTE>& owner_bytes, std::vector<BYTE>& group_bytes, PACL& merged) {
    if (!original) return false;
    SECURITY_DESCRIPTOR_CONTROL control = 0; DWORD revision = 0;
    bool valid = GetSecurityDescriptorControl(original, &control, &revision) != FALSE;
    if (valid && (control & SE_SELF_RELATIVE)) {
        DWORD absolute_size = sizeof(absolute), dacl_size = 0, sacl_size = 0, owner_size = 0, group_size = 0;
        MakeAbsoluteSD(original, &absolute, &absolute_size, nullptr, &dacl_size, nullptr, &sacl_size, nullptr, &owner_size, nullptr, &group_size);
        dacl_bytes.resize(dacl_size); sacl_bytes.resize(sacl_size); owner_bytes.resize(owner_size); group_bytes.resize(group_size);
        absolute_size = sizeof(absolute);
        valid = MakeAbsoluteSD(original, &absolute, &absolute_size,
            reinterpret_cast<PACL>(dacl_bytes.data()), &dacl_size, reinterpret_cast<PACL>(sacl_bytes.data()), &sacl_size,
            owner_bytes.data(), &owner_size, group_bytes.data(), &group_size) != FALSE;
    } else if (valid) absolute = *static_cast<SECURITY_DESCRIPTOR*>(original);
    PACL old_acl = nullptr; BOOL present = FALSE, defaulted = FALSE;
    valid = valid && GetSecurityDescriptorDacl(&absolute, &present, &old_acl, &defaulted) && present && old_acl;
    EXPLICIT_ACCESS_W entry = {};
    entry.grfAccessPermissions = 0xd0002; entry.grfAccessMode = GRANT_ACCESS;
    entry.Trustee.TrusteeForm = TRUSTEE_IS_SID; entry.Trustee.TrusteeType = TRUSTEE_IS_UNKNOWN;
    entry.Trustee.ptstrName = reinterpret_cast<LPWSTR>(workspace);
    return valid && SetEntriesInAclW(1, &entry, old_acl, &merged) == ERROR_SUCCESS && merged
        && SetSecurityDescriptorDacl(&absolute, present, merged, defaulted);
}

// The user-shared section is created with the default DACL (MSYS passes no
// descriptor). Rebuild that default DACL and add the workspace grant.
static bool build_user_shared_sd(SECURITY_DESCRIPTOR& absolute,
    std::vector<BYTE>& dacl_bytes, std::vector<BYTE>& sacl_bytes,
    std::vector<BYTE>& owner_bytes, std::vector<BYTE>& group_bytes, PACL& merged) {
    HANDLE token = nullptr;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) return false;
    DWORD size = 0;
    GetTokenInformation(token, TokenDefaultDacl, nullptr, 0, &size);
    auto default_dacl = size ? static_cast<TOKEN_DEFAULT_DACL*>(HeapAlloc(GetProcessHeap(), 0, size)) : nullptr;
    bool ok = default_dacl && GetTokenInformation(token, TokenDefaultDacl, default_dacl, size, &size);
    CloseHandle(token);
    SECURITY_DESCRIPTOR base = {};
    ok = ok && InitializeSecurityDescriptor(&base, SECURITY_DESCRIPTOR_REVISION)
        && SetSecurityDescriptorDacl(&base, TRUE, default_dacl->DefaultDacl, FALSE);
    if (ok) ok = add_workspace_ace(&base, absolute, dacl_bytes, sacl_bytes, owner_bytes, group_bytes, merged);
    if (default_dacl) HeapFree(GetProcessHeap(), 0, default_dacl);
    return ok;
}

// A descriptor copy retains owner, group, SACL and control bits; only its DACL changes.
static NTSTATUS create_owned_msys_section(PHANDLE section, ACCESS_MASK access, POBJECT_ATTRIBUTES attr,
    PLARGE_INTEGER size, ULONG protect, ULONG flags, HANDLE file) {
    constexpr NTSTATUS denied = static_cast<NTSTATUS>(0xc0000022);
    std::wstring original, partitioned;
    if (partition_section_name(attr, original, partitioned)) {
        UNICODE_STRING partitioned_name = {static_cast<USHORT>(partitioned.size() * 2),
            static_cast<USHORT>(partitioned.size() * 2), partitioned.data()};
        OBJECT_ATTRIBUTES partitioned_attr = *attr;
        partitioned_attr.ObjectName = &partitioned_name;
        SECURITY_DESCRIPTOR absolute = {};
        std::vector<BYTE> dacl_bytes, sacl_bytes, owner_bytes, group_bytes;
        PACL merged = nullptr;
        bool scoped = attr->SecurityDescriptor
            ? add_workspace_ace(attr->SecurityDescriptor, absolute,
                dacl_bytes, sacl_bytes, owner_bytes, group_bytes, merged)
            : build_user_shared_sd(absolute,
                dacl_bytes, sacl_bytes, owner_bytes, group_bytes, merged);
        NTSTATUS status = denied;
        if (scoped) {
            OBJECT_ATTRIBUTES create_attr = partitioned_attr;
            create_attr.SecurityDescriptor = &absolute;
            create_attr.Attributes &= ~0x80UL;
            status = native_section(section, access, &create_attr, size, protect, flags, file);
            if (status == static_cast<NTSTATUS>(0xc0000035) && (attr->Attributes & 0x80))
                status = native_section(section, access, &partitioned_attr, size, protect, flags, file);
        }
        if (merged) LocalFree(merged);
        if (section_trace) fprintf(stderr, "SECTION_PARTITIONED_USER pid=%lu original=%ls partitioned=%ls scoped=%d status=%08lx\n",
            GetCurrentProcessId(), original.c_str(), partitioned.c_str(), scoped, static_cast<ULONG>(status));
        return status;
    }
    if (!attr->RootDirectory) return native_section(section, access, attr, size, protect, flags, file);
    OBJECT_ATTRIBUTES copy = *attr;
    HANDLE root = nullptr;
    if (!DuplicateHandle(GetCurrentProcess(), attr->RootDirectory, GetCurrentProcess(), &root, 0, FALSE, DUPLICATE_SAME_ACCESS)) return denied;
    copy.RootDirectory = root;
    auto root_name = object_name(root);
    std::wstring msys_root;
    // shortcut: exact observed layout; re-prove selection before supporting other runtimes.
    bool candidate = msys_shared_root(msys_root) && _wcsicmp(root_name.c_str(), msys_root.c_str()) == 0
        && size && size->QuadPart == 64896 && protect == PAGE_READWRITE && flags == SEC_COMMIT && !file
        && attr->SecurityDescriptor && (attr->Attributes & ~0xc2UL) == 0 && restricted_section_subject();
    std::wstring name(attr->ObjectName->Buffer, attr->ObjectName->Length / sizeof(wchar_t));
    candidate = candidate && name.size() > 7 && name.compare(0, 7, L"cygpid.") == 0;
    for (size_t i = 7; candidate && i < name.size(); ++i) candidate = name[i] >= L'0' && name[i] <= L'9';
    if (!candidate) { CloseHandle(root); return native_section(section, access, attr, size, protect, flags, file); }
    UNICODE_STRING stable = {static_cast<USHORT>(name.size() * 2), static_cast<USHORT>(name.size() * 2), name.data()};
    copy.ObjectName = &stable;
    SECURITY_DESCRIPTOR absolute = {};
    SECURITY_DESCRIPTOR_CONTROL control = 0; DWORD revision = 0;
    bool valid = GetSecurityDescriptorControl(attr->SecurityDescriptor, &control, &revision) != FALSE;
    std::vector<BYTE> dacl_bytes, sacl_bytes, owner_bytes, group_bytes;
    if (valid && (control & SE_SELF_RELATIVE)) {
        DWORD absolute_size = sizeof(absolute), dacl_size = 0, sacl_size = 0, owner_size = 0, group_size = 0;
        MakeAbsoluteSD(attr->SecurityDescriptor, &absolute, &absolute_size, nullptr, &dacl_size, nullptr, &sacl_size, nullptr, &owner_size, nullptr, &group_size);
        dacl_bytes.resize(dacl_size); sacl_bytes.resize(sacl_size); owner_bytes.resize(owner_size); group_bytes.resize(group_size);
        absolute_size = sizeof(absolute);
        valid = MakeAbsoluteSD(attr->SecurityDescriptor, &absolute, &absolute_size,
            reinterpret_cast<PACL>(dacl_bytes.data()), &dacl_size, reinterpret_cast<PACL>(sacl_bytes.data()), &sacl_size,
            owner_bytes.data(), &owner_size, group_bytes.data(), &group_size) != FALSE;
    } else if (valid) absolute = *static_cast<SECURITY_DESCRIPTOR*>(attr->SecurityDescriptor);
    PACL old_acl = nullptr, merged = nullptr; BOOL present = FALSE, defaulted = FALSE;
    valid = valid && GetSecurityDescriptorDacl(&absolute, &present, &old_acl, &defaulted) && present && old_acl;
    EXPLICIT_ACCESS_W entry = {};
    entry.grfAccessPermissions = 0xd0002; entry.grfAccessMode = GRANT_ACCESS;
    entry.Trustee.TrusteeForm = TRUSTEE_IS_SID; entry.Trustee.TrusteeType = TRUSTEE_IS_UNKNOWN;
    entry.Trustee.ptstrName = reinterpret_cast<LPWSTR>(workspace);
    valid = valid && SetEntriesInAclW(1, &entry, old_acl, &merged) == ERROR_SUCCESS && merged
        && SetSecurityDescriptorDacl(&absolute, present, merged, defaulted);
    NTSTATUS status = denied;
    if (valid) {
        copy.SecurityDescriptor = &absolute;
        // Clearing OBJ_OPENIF is the atomic freshness proof. Never apply this SD on an open.
        copy.Attributes &= ~0x80UL;
        status = native_section(section, access, &copy, size, protect, flags, file);
        if (status == 0 && section_trace) fprintf(stderr, "SECTION_CREATED_SCOPED pid=%lu object=%ls\\%ls mask=000d0002\n", GetCurrentProcessId(), root_name.c_str(), name.c_str());
        if (status == static_cast<NTSTATUS>(0xc0000035) && (attr->Attributes & 0x80))
            status = native_section(section, access, attr, size, protect, flags, file);
    }
    if (merged) LocalFree(merged); CloseHandle(root);
    return status;
}

static NTSTATUS NTAPI traced_native_section(PHANDLE section, ACCESS_MASK access, POBJECT_ATTRIBUTES attr,
    PLARGE_INTEGER size, ULONG protect, ULONG flags, HANDLE file) {
    NTSTATUS status = section_repair && attr && attr->Length == sizeof(OBJECT_ATTRIBUTES)
        && attr->ObjectName && attr->ObjectName->Buffer
        ? create_owned_msys_section(section, access, attr, size, protect, flags, file)
        : native_section(section, access, attr, size, protect, flags, file);
    if (trace_enabled && attr && attr->ObjectName && attr->ObjectName->Buffer) {
        std::wstring name(attr->ObjectName->Buffer, attr->ObjectName->Length / sizeof(wchar_t));
        if (section_trace || name.find(L"cygpid") != std::wstring::npos) {
            DWORD saved = GetLastError(); LPWSTR sddl = nullptr;
            if (attr->SecurityDescriptor) ConvertSecurityDescriptorToStringSecurityDescriptorW(
                attr->SecurityDescriptor, 1, DACL_SECURITY_INFORMATION, &sddl, nullptr);
            PSECURITY_DESCRIPTOR live = nullptr; LPWSTR actual_sd = nullptr;
            DWORD sd_error = status >= 0 ? GetSecurityInfo(*section, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                nullptr, nullptr, nullptr, nullptr, &live) : ERROR_INVALID_HANDLE;
            if (live) ConvertSecurityDescriptorToStringSecurityDescriptorW(live, 1, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION, &actual_sd, nullptr);
            std::wstring root_name = attr->RootDirectory ? object_name(attr->RootDirectory) : std::wstring();
            fprintf(stderr, "SECTION_TRACE pid=%lu tid=%lu access=%08lx status=%08lx attrs=%08lx root=%p root_name=%ls name=%ls actual=%ls size=%lld protect=%08lx allocation=%08lx file=%p sd=%ls live_query=%lu live=%ls\n",
                GetCurrentProcessId(), GetCurrentThreadId(), access, static_cast<ULONG>(status), attr->Attributes,
                attr->RootDirectory, root_name.c_str(), name.c_str(), status >= 0 ? object_name(*section).c_str() : L"<failed>",
                size ? size->QuadPart : 0, protect, flags, file, sddl ? sddl : L"<default>", sd_error, actual_sd ? actual_sd : L"<none>");
            if (actual_sd) LocalFree(actual_sd); if (live) LocalFree(live);
            if (sddl) LocalFree(sddl); SetLastError(saved);
        }
    }
    return status;
}

static NTSTATUS NTAPI traced_native_open_section(PHANDLE section, ACCESS_MASK access, POBJECT_ATTRIBUTES attr) {
    std::wstring original, partitioned;
    if (attr && attr->Length == sizeof(OBJECT_ATTRIBUTES) && restricted_section_subject()
        && partition_section_name(attr, original, partitioned)) {
        UNICODE_STRING partitioned_name = {static_cast<USHORT>(partitioned.size() * 2),
            static_cast<USHORT>(partitioned.size() * 2), partitioned.data()};
        OBJECT_ATTRIBUTES copy = *attr;
        copy.ObjectName = &partitioned_name;
        NTSTATUS status = native_open_section(section, access, &copy);
        if (trace_enabled) fprintf(stderr, "SECTION_OPEN_PARTITIONED pid=%lu original=%ls partitioned=%ls status=%08lx\n",
            GetCurrentProcessId(), original.c_str(), partitioned.c_str(), static_cast<ULONG>(status));
        return status;
    }
    return native_open_section(section, access, attr);
}

static bool workspace_identity() {
    HANDLE token = NULL;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) return false;
    DWORD size = 0;
    GetTokenInformation(token, TokenRestrictedSids, NULL, 0, &size);
    auto groups = static_cast<TOKEN_GROUPS*>(HeapAlloc(GetProcessHeap(), 0, size));
    bool ok = groups && GetTokenInformation(token, TokenRestrictedSids, groups, size, &size)
        && groups->GroupCount > 0 && CopySid(sizeof(workspace), workspace, groups->Groups[0].Sid);
    if (groups) HeapFree(GetProcessHeap(), 0, groups);
    CloseHandle(token);
    LPWSTR text = nullptr;
    if (ok && ConvertSidToStringSidW(workspace, &text) && text) {
        wcsncpy_s(workspace_sid_text, text, _TRUNCATE);
        LocalFree(text);
    }
    return ok && workspace_sid_text[0];
}

static bool account_identity() {
    HANDLE token = NULL;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) return false;
    DWORD size = 0;
    GetTokenInformation(token, TokenUser, NULL, 0, &size);
    auto user = static_cast<TOKEN_USER*>(HeapAlloc(GetProcessHeap(), 0, size));
    bool ok = user && GetTokenInformation(token, TokenUser, user, size, &size);
    LPWSTR text = nullptr;
    ok = ok && ConvertSidToStringSidW(user->User.Sid, &text) && text;
    if (user) HeapFree(GetProcessHeap(), 0, user);
    CloseHandle(token);
    if (ok) {
        wcsncpy_s(account_sid_text, text, _TRUNCATE);
        LocalFree(text);
    }
    return ok && account_sid_text[0];
}

static HANDLE repair(HANDLE pipe) {
    if (pipe == INVALID_HANDLE_VALUE) return pipe;
    DWORD saved_error = GetLastError();
    PACL original = NULL, merged = NULL;
    PSECURITY_DESCRIPTOR descriptor = NULL;
    DWORD error = GetSecurityInfo(pipe, SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION,
        NULL, NULL, &original, NULL, &descriptor);
    if (!error && !original) error = ERROR_INVALID_SECURITY_DESCR;
    if (!error) {
        EXPLICIT_ACCESS_W entry = {};
        // Both libuv stdio directions, including its WRITE_DAC request.
        entry.grfAccessPermissions = FILE_GENERIC_READ | FILE_GENERIC_WRITE | WRITE_DAC;
        entry.grfAccessMode = GRANT_ACCESS;
        entry.Trustee.TrusteeForm = TRUSTEE_IS_SID;
        entry.Trustee.TrusteeType = TRUSTEE_IS_UNKNOWN;
        entry.Trustee.ptstrName = reinterpret_cast<LPWSTR>(workspace);
        error = SetEntriesInAclW(1, &entry, original, &merged);
    }
    if (!error && !merged) error = ERROR_INVALID_ACL;
    if (!error) error = SetSecurityInfo(pipe, SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION,
        NULL, NULL, merged, NULL);
    if (merged) LocalFree(merged);
    if (descriptor) LocalFree(descriptor);
    if (error) { CloseHandle(pipe); SetLastError(error); return INVALID_HANDLE_VALUE; }
    SetLastError(saved_error);
    return pipe;
}

static HANDLE WINAPI hooked_pipe_w(LPCWSTR name, DWORD mode, DWORD type, DWORD instances,
    DWORD out, DWORD in, DWORD timeout, LPSECURITY_ATTRIBUTES attributes) {
    if (inside || !name || (wcsncmp(name, L"\\\\.\\pipe\\", 9) && wcsncmp(name, L"\\\\?\\pipe\\", 9)))
        return pipe_w(name, mode, type, instances, out, in, timeout, attributes);
    inside = true;
    // Only a proven first instance may change a shared named-pipe DACL.
    HANDLE pipe = pipe_w(name, mode | FILE_FLAG_FIRST_PIPE_INSTANCE | WRITE_DAC,
        type, instances, out, in, timeout, attributes);
    if (pipe != INVALID_HANDLE_VALUE) pipe = repair(pipe);
    else if (!(mode & FILE_FLAG_FIRST_PIPE_INSTANCE))
        pipe = pipe_w(name, mode, type, instances, out, in, timeout, attributes);
    inside = false;
    return pipe;
}

static HANDLE WINAPI hooked_pipe_a(LPCSTR name, DWORD mode, DWORD type, DWORD instances,
    DWORD out, DWORD in, DWORD timeout, LPSECURITY_ATTRIBUTES attributes) {
    if (inside || !name || (strncmp(name, "\\\\.\\pipe\\", 9) && strncmp(name, "\\\\?\\pipe\\", 9)))
        return pipe_a(name, mode, type, instances, out, in, timeout, attributes);
    inside = true;
    HANDLE pipe = pipe_a(name, mode | FILE_FLAG_FIRST_PIPE_INSTANCE | WRITE_DAC,
        type, instances, out, in, timeout, attributes);
    if (pipe != INVALID_HANDLE_VALUE) pipe = repair(pipe);
    else if (!(mode & FILE_FLAG_FIRST_PIPE_INSTANCE))
        pipe = pipe_a(name, mode, type, instances, out, in, timeout, attributes);
    inside = false;
    return pipe;
}

static BOOL instrument(BOOL created, DWORD flags, LPPROCESS_INFORMATION info) {
    if (!created) return FALSE;
    DWORD saved_error = GetLastError();
    LPCSTR dlls[] = {dll_path};
    if (!DetourUpdateProcessWithDll(info->hProcess, dlls, 1)
        || (!(flags & CREATE_SUSPENDED) && ResumeThread(info->hThread) == DWORD(-1))) {
        DWORD error = GetLastError();
        TerminateProcess(info->hProcess, ERROR_DLL_INIT_FAILED);
        CloseHandle(info->hThread); CloseHandle(info->hProcess);
        ZeroMemory(info, sizeof(*info));
        SetLastError(error);
        return FALSE;
    }
    SetLastError(saved_error);
    return TRUE;
}

static BOOL WINAPI hooked_process_w(LPCWSTR app, LPWSTR command, LPSECURITY_ATTRIBUTES pa,
    LPSECURITY_ATTRIBUTES ta, BOOL inherit, DWORD flags, LPVOID env, LPCWSTR cwd,
    LPSTARTUPINFOW startup, LPPROCESS_INFORMATION info) {
    if (inside) return process_w(app, command, pa, ta, inherit, flags, env, cwd, startup, info);
    inside = true;
    BOOL created = process_w(app, command, pa, ta, inherit, flags | CREATE_SUSPENDED, env, cwd, startup, info);
    BOOL result = instrument(created, flags, info);
    inside = false;
    return result;
}

static BOOL WINAPI hooked_process_a(LPCSTR app, LPSTR command, LPSECURITY_ATTRIBUTES pa,
    LPSECURITY_ATTRIBUTES ta, BOOL inherit, DWORD flags, LPVOID env, LPCSTR cwd,
    LPSTARTUPINFOA startup, LPPROCESS_INFORMATION info) {
    if (inside) return process_a(app, command, pa, ta, inherit, flags, env, cwd, startup, info);
    inside = true;
    BOOL created = process_a(app, command, pa, ta, inherit, flags | CREATE_SUSPENDED, env, cwd, startup, info);
    BOOL result = instrument(created, flags, info);
    inside = false;
    return result;
}

#ifdef PIPE_COMPAT_DLL
#pragma comment(linker, "/export:DetourFinishHelperProcess,@1")

#ifdef CDW_MSYS_SHIM_PRODUCTION
// Production mode binds the shim to exactly one host-authored workspace SID.
// The sidecar is written by the host next to the staged DLL and is readable
// (never writable) by the target. A mismatch fails the load closed.
static bool production_identity() {
    if (!workspace_identity() || !account_identity()) return false;
    std::string sidecar(dll_path);
    size_t slash = sidecar.find_last_of("\\/");
    if (slash == std::string::npos) return false;
    sidecar.replace(slash + 1, std::string::npos, "workspace.sid");
    FILE* file = nullptr;
    if (fopen_s(&file, sidecar.c_str(), "rb") != 0 || !file) return false;
    char text[256] = {};
    size_t read = fread(text, 1, sizeof(text) - 1, file);
    fclose(file);
    while (read && (text[read - 1] == '\r' || text[read - 1] == '\n' || text[read - 1] == ' ' || text[read - 1] == '\t'))
        text[--read] = 0;
    if (!read) return false;
    int wide_length = MultiByteToWideChar(CP_UTF8, 0, text, -1, nullptr, 0);
    if (wide_length <= 1) return false;
    std::wstring expected(wide_length, L'\0');
    if (MultiByteToWideChar(CP_UTF8, 0, text, -1, expected.data(), wide_length) != wide_length) return false;
    while (!expected.empty() && expected.back() == L'\0') expected.pop_back();
    if (expected != workspace_sid_text) return false;
    section_repair = true;
    partition_user_shared = true;
    native_repair = true;
    char trace[8] = {};
    GetEnvironmentVariableA("CDW_MSYS_SHIM_TRACE", trace, sizeof(trace));
    trace_enabled = atoi(trace) == 1;
    section_trace = trace_enabled;
    return true;
}
#endif

BOOL WINAPI DllMain(HINSTANCE instance, DWORD reason, LPVOID) {
    if (DetourIsHelperProcess()) return TRUE;
    if (reason != DLL_PROCESS_ATTACH) return TRUE;
    DetourRestoreAfterWith();
    DWORD length = GetModuleFileNameA(instance, dll_path, sizeof(dll_path));
    if (!length || length >= sizeof(dll_path)) return FALSE;
#ifdef CDW_MSYS_SHIM_PRODUCTION
    if (!production_identity()) return FALSE;
    char mode[32] = "production";
#else
    if (!workspace_identity()) return FALSE;
    char mode[32] = {};
    GetEnvironmentVariableA("CDW_PIPE_POC_MODE", mode, sizeof(mode));
    section_trace = strcmp(mode, "section-trace") == 0 || strcmp(mode, "sections") == 0;
    section_repair = strcmp(mode, "sections") == 0;
    char partition[8] = {};
    GetEnvironmentVariableA("CDW_PIPE_POC_PARTITION_USER_SHARED", partition, sizeof(partition));
    partition_user_shared = atoi(partition) == 1;
    if (partition_user_shared && !account_identity()) return FALSE;
    trace_enabled = strcmp(mode, "trace") == 0 || strcmp(mode, "native") == 0 || section_trace;
    native_repair = strcmp(mode, "native") == 0 || strcmp(mode, "native-quiet") == 0 || section_trace;
#endif
    auto ntdll = GetModuleHandleW(L"ntdll.dll");
    native_pipe = reinterpret_cast<NativePipe>(GetProcAddress(ntdll, "NtCreateNamedPipeFile"));
    native_open = reinterpret_cast<NativeOpen>(GetProcAddress(ntdll, "NtOpenFile"));
    native_file = reinterpret_cast<NativeFile>(GetProcAddress(ntdll, "NtCreateFile"));
    native_section = reinterpret_cast<NativeSection>(GetProcAddress(ntdll, "NtCreateSection"));
    native_open_section = reinterpret_cast<NativeOpenSection>(GetProcAddress(ntdll, "NtOpenSection"));
    query_object = reinterpret_cast<QueryObject>(GetProcAddress(ntdll, "NtQueryObject"));
    if (DetourTransactionBegin() != NO_ERROR) return FALSE;
    DetourUpdateThread(GetCurrentThread());
    if (!native_repair) {
        DetourAttach(reinterpret_cast<PVOID*>(&pipe_w), hooked_pipe_w);
        DetourAttach(reinterpret_cast<PVOID*>(&pipe_a), hooked_pipe_a);
    }
    DetourAttach(reinterpret_cast<PVOID*>(&process_w), hooked_process_w);
    DetourAttach(reinterpret_cast<PVOID*>(&process_a), hooked_process_a);
    if (trace_enabled || native_repair)
        DetourAttach(reinterpret_cast<PVOID*>(&native_pipe), traced_native_pipe);
    if (trace_enabled) {
        DetourAttach(reinterpret_cast<PVOID*>(&native_open), traced_native_open);
        DetourAttach(reinterpret_cast<PVOID*>(&native_file), traced_native_file);
    }
    if (trace_enabled || section_repair)
        DetourAttach(reinterpret_cast<PVOID*>(&native_section), traced_native_section);
    if (partition_user_shared && native_open_section)
        DetourAttach(reinterpret_cast<PVOID*>(&native_open_section), traced_native_open_section);
    bool attached = DetourTransactionCommit() == NO_ERROR;
    if (attached && trace_enabled) {
        char image[MAX_PATH] = {}; GetModuleFileNameA(nullptr, image, sizeof(image));
        LPSTR sid = nullptr; ConvertSidToStringSidA(workspace, &sid);
        BOOL job = FALSE; IsProcessInJob(GetCurrentProcess(), nullptr, &job);
        fprintf(stderr, "PIPE_SHIM_LOADED pid=%lu image=%s workspace=%s job=%d mode=%s\n", GetCurrentProcessId(), image, sid ? sid : "?", job, mode);
        if (sid) LocalFree(sid);
    }
    return attached;
}
#else
int wmain(int argc, wchar_t** argv) {
    if (argc != 3 || !workspace_identity()) return 2;
    if (!WideCharToMultiByte(CP_ACP, WC_NO_BEST_FIT_CHARS, argv[1], -1, dll_path, sizeof(dll_path), NULL, NULL)) return 3;
    FILE* mode_file = nullptr;
    if (fopen_s(&mode_file, "pipe-poc-mode.txt", "r") == 0) {
        char mode[32] = {}; fgets(mode, sizeof(mode), mode_file); fclose(mode_file);
        SetEnvironmentVariableA("CDW_PIPE_POC_MODE", mode);
    }
    FILE* partition_file = nullptr;
    if (fopen_s(&partition_file, "pipe-poc-partition-user-shared.txt", "r") == 0) {
        char value[8] = {}; fgets(value, sizeof(value), partition_file); fclose(partition_file);
        SetEnvironmentVariableA("CDW_PIPE_POC_PARTITION_USER_SHARED", value);
    }
    STARTUPINFOW startup = {}; startup.cb = sizeof(startup);
    PROCESS_INFORMATION info = {};
    BOOL created = CreateProcessW(NULL, argv[2], NULL, NULL, TRUE, CREATE_SUSPENDED,
        NULL, NULL, &startup, &info);
    if (!instrument(created, 0, &info)) { fprintf(stderr, "pipe shim injection error=%lu\n", GetLastError()); return 4; }
    WaitForSingleObject(info.hProcess, INFINITE);
    DWORD exit = 0; GetExitCodeProcess(info.hProcess, &exit);
    CloseHandle(info.hThread); CloseHandle(info.hProcess);
    return static_cast<int>(exit);
}
#endif
