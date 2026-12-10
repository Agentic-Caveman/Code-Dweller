#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <aclapi.h>
#include <sddl.h>
#include <winternl.h>

#include <algorithm>
#include <array>
#include <cstdio>
#include <cstdint>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

namespace {

constexpr ACCESS_MASK kExactAccess = 0x000F0007;
constexpr ACCESS_MASK kReadWriteQuery = 0x00000007;
constexpr ACCESS_MASK kSectionAllAccess = 0x000F001F;
constexpr LONG kAccessDenied = static_cast<LONG>(0xC0000022);
constexpr ULONG kObjOpenIf = 0x00000080;
constexpr ULONG kObjCaseInsensitive = 0x00000040;

using NtCreateSectionFn = NTSTATUS(NTAPI*)(PHANDLE, ACCESS_MASK, POBJECT_ATTRIBUTES,
    PLARGE_INTEGER, ULONG, ULONG, HANDLE);
using NtOpenSectionFn = NTSTATUS(NTAPI*)(PHANDLE, ACCESS_MASK, POBJECT_ATTRIBUTES);

struct Handle {
    HANDLE value = nullptr;
    ~Handle() { if (value && value != INVALID_HANDLE_VALUE) CloseHandle(value); }
    Handle() = default;
    explicit Handle(HANDLE raw) : value(raw) {}
    Handle(const Handle&) = delete;
    Handle& operator=(const Handle&) = delete;
    Handle(Handle&& other) noexcept : value(other.value) { other.value = nullptr; }
    Handle& operator=(Handle&& other) noexcept {
        if (this != &other) {
            if (value && value != INVALID_HANDLE_VALUE) CloseHandle(value);
            value = other.value;
            other.value = nullptr;
        }
        return *this;
    }
};

struct LocalMemory {
    HLOCAL value = nullptr;
    ~LocalMemory() { if (value) LocalFree(value); }
    LocalMemory() = default;
    explicit LocalMemory(HLOCAL raw) : value(raw) {}
    LocalMemory(const LocalMemory&) = delete;
    LocalMemory& operator=(const LocalMemory&) = delete;
    LocalMemory(LocalMemory&& other) noexcept : value(other.value) { other.value = nullptr; }
    LocalMemory& operator=(LocalMemory&& other) noexcept {
        if (this != &other) {
            if (value) LocalFree(value);
            value = other.value;
            other.value = nullptr;
        }
        return *this;
    }
};

struct Ace {
    std::vector<BYTE> bytes;
    BYTE type = 0;
    ACCESS_MASK mask = 0;
    std::string sid;
};

struct SecuritySnapshot {
    LocalMemory descriptor;
    PSID owner = nullptr;
    PSID group = nullptr;
    PACL dacl = nullptr;
    std::vector<Ace> aces;
};

[[noreturn]] void fail(const std::string& message) {
    throw std::runtime_error(message);
}

void require(bool condition, const std::string& message) {
    if (!condition) fail(message);
}

void require_win(BOOL succeeded, const char* operation) {
    if (!succeeded) fail(std::string(operation) + " GetLastError=" + std::to_string(GetLastError()));
}

void require_acl(DWORD status, const char* operation) {
    if (status != ERROR_SUCCESS) fail(std::string(operation) + " status=" + std::to_string(status));
}

std::string utf8_text(const wchar_t* wide) {
    const int bytes = WideCharToMultiByte(CP_UTF8, 0, wide, -1, nullptr, 0, nullptr, nullptr);
    require(bytes > 0, "WideCharToMultiByte(SID) failed");
    std::string result(static_cast<size_t>(bytes), '\0');
    require(WideCharToMultiByte(CP_UTF8, 0, wide, -1, result.data(), bytes, nullptr, nullptr) > 0,
        "WideCharToMultiByte(SID) failed");
    result.resize(static_cast<size_t>(bytes - 1));
    return result;
}

std::string sid_text(PSID sid) {
    LPWSTR wide = nullptr;
    require_win(ConvertSidToStringSidW(sid, &wide), "ConvertSidToStringSidW");
    LocalMemory memory(reinterpret_cast<HLOCAL>(wide));
    return utf8_text(wide);
}

PSID token_sid(HANDLE token, TOKEN_INFORMATION_CLASS information_class, std::vector<BYTE>& storage) {
    DWORD needed = 0;
    GetTokenInformation(token, information_class, nullptr, 0, &needed);
    require(needed != 0, "GetTokenInformation size query failed: " + std::to_string(GetLastError()));
    storage.resize(needed);
    require_win(GetTokenInformation(token, information_class, storage.data(), needed, &needed),
        "GetTokenInformation");
    if (information_class == TokenUser) return reinterpret_cast<TOKEN_USER*>(storage.data())->User.Sid;
    auto* groups = reinterpret_cast<TOKEN_GROUPS*>(storage.data());
    require(groups->GroupCount != 0, "TokenRestrictedSids is empty");
    return groups->Groups[0].Sid;
}

PSID well_known_sid(WELL_KNOWN_SID_TYPE type, std::array<BYTE, SECURITY_MAX_SID_SIZE>& storage) {
    DWORD size = static_cast<DWORD>(storage.size());
    require_win(CreateWellKnownSid(type, nullptr, storage.data(), &size), "CreateWellKnownSid");
    return storage.data();
}

EXPLICIT_ACCESS_W access_entry(PSID sid, ACCESS_MASK mask) {
    EXPLICIT_ACCESS_W entry{};
    entry.grfAccessPermissions = mask;
    entry.grfAccessMode = GRANT_ACCESS;
    entry.grfInheritance = NO_INHERITANCE;
    entry.Trustee.TrusteeForm = TRUSTEE_IS_SID;
    entry.Trustee.TrusteeType = TRUSTEE_IS_UNKNOWN;
    entry.Trustee.ptstrName = reinterpret_cast<LPWSTR>(sid);
    return entry;
}

SECURITY_ATTRIBUTES initial_security_attributes(PSID account_sid, PACL* acl_out) {
    std::array<BYTE, SECURITY_MAX_SID_SIZE> admins_storage{};
    std::array<BYTE, SECURITY_MAX_SID_SIZE> system_storage{};
    std::array<BYTE, SECURITY_MAX_SID_SIZE> world_storage{};
    PSID admins_sid = well_known_sid(WinBuiltinAdministratorsSid, admins_storage);
    PSID system_sid = well_known_sid(WinLocalSystemSid, system_storage);
    PSID world_sid = well_known_sid(WinWorldSid, world_storage);
    EXPLICIT_ACCESS_W entries[] = {
        access_entry(account_sid, GENERIC_ALL),
        access_entry(admins_sid, GENERIC_ALL),
        access_entry(system_sid, GENERIC_ALL),
        access_entry(world_sid, SECTION_MAP_READ),
    };
    require_acl(SetEntriesInAclW(static_cast<ULONG>(sizeof(entries) / sizeof(entries[0])), entries, nullptr, acl_out),
        "SetEntriesInAclW(initial)");

    static SECURITY_DESCRIPTOR descriptor;
    require_win(InitializeSecurityDescriptor(&descriptor, SECURITY_DESCRIPTOR_REVISION),
        "InitializeSecurityDescriptor");
    require_win(SetSecurityDescriptorDacl(&descriptor, TRUE, *acl_out, FALSE),
        "SetSecurityDescriptorDacl");
    require_win(SetSecurityDescriptorControl(&descriptor, SE_DACL_PROTECTED, SE_DACL_PROTECTED),
        "SetSecurityDescriptorControl");
    return SECURITY_ATTRIBUTES{sizeof(SECURITY_ATTRIBUTES), &descriptor, FALSE};
}

SecuritySnapshot read_security(HANDLE object) {
    SecuritySnapshot result;
    PSECURITY_DESCRIPTOR descriptor = nullptr;
    require_acl(GetSecurityInfo(object, SE_KERNEL_OBJECT,
        OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
        &result.owner, &result.group, &result.dacl, nullptr, &descriptor), "GetSecurityInfo");
    result.descriptor = LocalMemory(reinterpret_cast<HLOCAL>(descriptor));
    require(result.dacl != nullptr, "refusing to modify a section with a null DACL");
    require(result.owner != nullptr && result.group != nullptr, "section owner/group missing from descriptor");

    ACL_SIZE_INFORMATION info{};
    require_win(GetAclInformation(result.dacl, &info, sizeof(info), AclSizeInformation),
        "GetAclInformation");
    result.aces.reserve(info.AceCount);
    for (DWORD index = 0; index < info.AceCount; ++index) {
        void* raw = nullptr;
        require_win(GetAce(result.dacl, index, &raw), "GetAce");
        auto* header = static_cast<ACE_HEADER*>(raw);
        Ace ace;
        ace.type = header->AceType;
        ace.bytes.assign(static_cast<BYTE*>(raw), static_cast<BYTE*>(raw) + header->AceSize);
        if (header->AceType == ACCESS_ALLOWED_ACE_TYPE) {
            auto* allowed = static_cast<ACCESS_ALLOWED_ACE*>(raw);
            ace.mask = allowed->Mask;
            ace.sid = sid_text(reinterpret_cast<PSID>(&allowed->SidStart));
        }
        result.aces.push_back(std::move(ace));
    }
    return result;
}

bool same_sid(PSID left, PSID right) {
    return left && right && EqualSid(left, right);
}

bool original_aces_preserved(const SecuritySnapshot& original, const SecuritySnapshot& current) {
    return std::all_of(original.aces.begin(), original.aces.end(), [&](const Ace& old_ace) {
        return std::any_of(current.aces.begin(), current.aces.end(), [&](const Ace& new_ace) {
            return old_ace.bytes == new_ace.bytes;
        });
    });
}

bool same_aces(const SecuritySnapshot& left, const SecuritySnapshot& right) {
    if (left.aces.size() != right.aces.size()) return false;
    for (size_t i = 0; i < left.aces.size(); ++i) {
        if (left.aces[i].bytes != right.aces[i].bytes) return false;
    }
    return true;
}

ACCESS_MASK workspace_ace_mask(const SecuritySnapshot& descriptor, const std::string& workspace_sid) {
    ACCESS_MASK mask = 0;
    size_t matches = 0;
    for (const auto& ace : descriptor.aces) {
        if (ace.type == ACCESS_ALLOWED_ACE_TYPE && ace.sid == workspace_sid) {
            mask |= ace.mask;
            ++matches;
        }
    }
    require(matches == 1, "workspace SID must have exactly one allow ACE in the live DACL");
    return mask;
}

ACCESS_MASK allow_ace_mask(const SecuritySnapshot& descriptor, const std::string& sid) {
    ACCESS_MASK mask = 0;
    size_t matches = 0;
    for (const auto& ace : descriptor.aces) {
        if (ace.type == ACCESS_ALLOWED_ACE_TYPE && ace.sid == sid) {
            mask |= ace.mask;
            ++matches;
        }
    }
    require(matches == 1, "expected exactly one explicit allow ACE for SID " + sid);
    return mask;
}

SecuritySnapshot grant_workspace_mask(HANDLE object, PSID workspace_sid, ACCESS_MASK mask,
    const SecuritySnapshot& original, const std::string& workspace_sid_text) {
    SecuritySnapshot before = read_security(object);
    EXPLICIT_ACCESS_W entry = access_entry(workspace_sid, mask);
    PACL replacement = nullptr;
    require_acl(SetEntriesInAclW(1, &entry, before.dacl, &replacement), "SetEntriesInAclW(workspace)");
    LocalMemory replacement_memory(reinterpret_cast<HLOCAL>(replacement));
    require_acl(SetSecurityInfo(object, SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION,
        nullptr, nullptr, replacement, nullptr), "SetSecurityInfo(section DACL)");
    SecuritySnapshot after = read_security(object);
    const bool preserved = original_aces_preserved(original, after);
    const bool owner_group_preserved = same_sid(original.owner, after.owner) && same_sid(original.group, after.group);
    const ACCESS_MASK readback_mask = workspace_ace_mask(after, workspace_sid_text);
    require(preserved, "SetSecurityInfo changed or removed an original ACE");
    require(owner_group_preserved, "SetSecurityInfo changed the section owner or group");
    require(readback_mask == mask, "workspace ACE readback mask differs from requested mask");
    std::printf("SECTION_A dacl_readback grant=0x%08lX count=%zu workspace_mask=0x%08lX original_aces_preserved=1 owner_group_preserved=1\n",
        static_cast<unsigned long>(mask), after.aces.size(), static_cast<unsigned long>(readback_mask));
    return after;
}

NtCreateSectionFn nt_create_section() {
    HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
    require(ntdll != nullptr, "GetModuleHandleW(ntdll.dll) failed");
    auto function = reinterpret_cast<NtCreateSectionFn>(GetProcAddress(ntdll, "NtCreateSection"));
    require(function != nullptr, "NtCreateSection export is unavailable");
    return function;
}

NtOpenSectionFn nt_open_section() {
    HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
    require(ntdll != nullptr, "GetModuleHandleW(ntdll.dll) failed");
    auto function = reinterpret_cast<NtOpenSectionFn>(GetProcAddress(ntdll, "NtOpenSection"));
    require(function != nullptr, "NtOpenSection export is unavailable");
    return function;
}

std::wstring native_object_name(const std::wstring& local_name) {
    const std::wstring global_prefix = L"Global\\";
    if (local_name.rfind(global_prefix, 0) == 0) {
        return L"\\BaseNamedObjects\\" + local_name.substr(global_prefix.size());
    }
    const std::wstring prefix = L"Local\\";
    require(local_name.rfind(prefix, 0) == 0, "object name must use the Local or Global namespace");
    DWORD session = 0;
    require_win(ProcessIdToSessionId(GetCurrentProcessId(), &session), "ProcessIdToSessionId");
    std::wstring base = L"\\BaseNamedObjects\\";
    if (session != 0) base = L"\\Sessions\\" + std::to_wstring(session) + L"\\BaseNamedObjects\\";
    return base + local_name.substr(prefix.size());
}

NTSTATUS open_section(NtCreateSectionFn create, const std::wstring& local_name,
    ACCESS_MASK desired, HANDLE* section) {
    const std::wstring native_name = native_object_name(local_name);
    UNICODE_STRING name{};
    name.Buffer = const_cast<PWSTR>(native_name.c_str());
    name.Length = static_cast<USHORT>(native_name.size() * sizeof(wchar_t));
    name.MaximumLength = name.Length;
    OBJECT_ATTRIBUTES attributes{};
    attributes.Length = sizeof(attributes);
    attributes.ObjectName = &name;
    attributes.Attributes = kObjOpenIf;
    LARGE_INTEGER size{};
    size.QuadPart = 4096;
    *section = nullptr;
    return create(section, desired, &attributes, &size, PAGE_READWRITE, SEC_COMMIT, nullptr);
}

NTSTATUS open_exact_section(NtCreateSectionFn create, const std::wstring& local_name,
    HANDLE* section) {
    return open_section(create, local_name, kExactAccess, section);
}

NTSTATUS open_existing_section(NtOpenSectionFn open, const std::wstring& local_name,
    ACCESS_MASK desired, HANDLE* section) {
    const std::wstring native_name = native_object_name(local_name);
    UNICODE_STRING name{};
    name.Buffer = const_cast<PWSTR>(native_name.c_str());
    name.Length = static_cast<USHORT>(native_name.size() * sizeof(wchar_t));
    name.MaximumLength = name.Length;
    OBJECT_ATTRIBUTES attributes{};
    attributes.Length = sizeof(attributes);
    attributes.ObjectName = &name;
    attributes.Attributes = kObjCaseInsensitive;
    *section = nullptr;
    return open(section, desired, &attributes);
}

NTSTATUS open_existing_exact_section(NtOpenSectionFn open, const std::wstring& local_name,
    HANDLE* section) {
    return open_existing_section(open, local_name, kExactAccess, section);
}

void require_collision_without_open_if(NtCreateSectionFn create, const std::wstring& local_name,
    PSID workspace_sid, const SecuritySnapshot& original, HANDLE mapping) {
    EXPLICIT_ACCESS_W entry = access_entry(workspace_sid, kExactAccess);
    PACL proposed_acl = nullptr;
    require_acl(SetEntriesInAclW(1, &entry, nullptr, &proposed_acl), "SetEntriesInAclW(proposal)");
    LocalMemory proposed_acl_memory(reinterpret_cast<HLOCAL>(proposed_acl));
    SECURITY_DESCRIPTOR proposed_descriptor{};
    require_win(InitializeSecurityDescriptor(&proposed_descriptor, SECURITY_DESCRIPTOR_REVISION),
        "InitializeSecurityDescriptor(proposal)");
    require_win(SetSecurityDescriptorDacl(&proposed_descriptor, TRUE, proposed_acl, FALSE),
        "SetSecurityDescriptorDacl(proposal)");
    require_win(SetSecurityDescriptorControl(&proposed_descriptor, SE_DACL_PROTECTED, SE_DACL_PROTECTED),
        "SetSecurityDescriptorControl(proposal)");

    ACL_SIZE_INFORMATION proposal_info{};
    require_win(GetAclInformation(proposed_acl, &proposal_info, sizeof(proposal_info), AclSizeInformation),
        "GetAclInformation(proposal)");
    require(proposal_info.AceCount == 1 && original.aces.size() != proposal_info.AceCount,
        "collision proposal must have a different DACL from the live object");

    const std::wstring name_text = native_object_name(local_name);
    UNICODE_STRING name{};
    name.Buffer = const_cast<PWSTR>(name_text.c_str());
    name.Length = static_cast<USHORT>(name_text.size() * sizeof(wchar_t));
    name.MaximumLength = name.Length;
    OBJECT_ATTRIBUTES attributes{};
    attributes.Length = sizeof(attributes);
    attributes.ObjectName = &name;
    attributes.SecurityDescriptor = &proposed_descriptor;
    LARGE_INTEGER size{};
    size.QuadPart = 4096;
    HANDLE unexpected = nullptr;
    NTSTATUS status = create(&unexpected, kExactAccess, &attributes, &size,
        PAGE_READWRITE, SEC_COMMIT, nullptr);
    if (unexpected) CloseHandle(unexpected);
    SecuritySnapshot current = read_security(mapping);
    const bool unchanged = same_aces(original, current)
        && same_sid(original.owner, current.owner) && same_sid(original.group, current.group);
    std::printf("SECTION_A collision_gate status=0x%08lX desired=0x%08lX proposal_acl_count=%lu proposal_dacl_different=1 dacl_unchanged=%u\n",
        static_cast<unsigned long>(status), static_cast<unsigned long>(kExactAccess),
        static_cast<unsigned long>(proposal_info.AceCount), static_cast<unsigned>(unchanged));
    require(static_cast<ULONG>(status) == 0xC0000035, "NtCreateSection without OBJ_OPENIF did not return STATUS_OBJECT_NAME_COLLISION");
    require(unchanged, "collision attempt changed the live DACL, owner, or group");
}

void require_denied(NTSTATUS status, HANDLE section, const char* stage) {
    if (section) CloseHandle(section);
    std::printf("SECTION_A %s=0x%08lX desired=0x%08lX\n", stage,
        static_cast<unsigned long>(status), static_cast<unsigned long>(kExactAccess));
    require(status == kAccessDenied, std::string(stage) + " did not return STATUS_ACCESS_DENIED");
}

Handle create_fresh_mapping(const std::wstring& name, SECURITY_ATTRIBUTES* security,
    DWORD* creation_error) {
    SetLastError(ERROR_SUCCESS);
    HANDLE raw = CreateFileMappingW(INVALID_HANDLE_VALUE, security, PAGE_READWRITE, 0, 4096, name.c_str());
    *creation_error = GetLastError();
    if (!raw) fail("CreateFileMappingW failed GetLastError=" + std::to_string(*creation_error));
    Handle mapping(raw);
    if (*creation_error == ERROR_ALREADY_EXISTS) {
        fail("CreateFileMappingW found a pre-existing object; refusing to inspect or mutate it");
    }
    return mapping;
}

NTSTATUS test_candidate_mask(const std::wstring& base_name, const wchar_t* suffix, ACCESS_MASK candidate,
    SECURITY_ATTRIBUTES* security, PSID workspace_sid, const std::string& workspace_text,
    NtCreateSectionFn create) {
    const std::wstring name = base_name + suffix;
    DWORD creation_error = 0;
    Handle mapping = create_fresh_mapping(name, security, &creation_error);
    SecuritySnapshot original = read_security(mapping.value);
    grant_workspace_mask(mapping.value, workspace_sid, candidate, original, workspace_text);
    HANDLE opened = nullptr;
    NTSTATUS status = open_exact_section(create, name, &opened);
    if (opened) CloseHandle(opened);
    std::printf("SECTION_A candidate=0x%08lX creation_last_error=%lu fresh=1 exact_status=0x%08lX name=%s\n",
        static_cast<unsigned long>(candidate), creation_error, static_cast<unsigned long>(status),
        utf8_text(name.c_str()).c_str());
    require(creation_error != ERROR_ALREADY_EXISTS, "candidate section was not newly created");
    require(status >= 0 || status == kAccessDenied,
        "candidate NtCreateSection returned neither success nor STATUS_ACCESS_DENIED");
    return status;
}

void write_marker(const std::wstring& path, const std::string& text) {
    Handle file(CreateFileW(path.c_str(), GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
        nullptr, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr));
    require(file.value != INVALID_HANDLE_VALUE, "CreateFileW(ready marker) failed");
    DWORD written = 0;
    require_win(WriteFile(file.value, text.data(), static_cast<DWORD>(text.size()), &written, nullptr),
        "WriteFile(ready marker)");
    require(written == text.size(), "short write to ready marker");
}

void wait_for_release(const std::wstring& path) {
    const ULONGLONG deadline = GetTickCount64() + 60000;
    while (GetTickCount64() < deadline) {
        if (GetFileAttributesW(path.c_str()) != INVALID_FILE_ATTRIBUTES) return;
        Sleep(20);
    }
    fail("timed out waiting for workspace B section probe");
}

int create_probe(const std::wstring& object_name, const std::wstring& ready_path,
    const std::wstring& release_path) {
    Handle token;
    require_win(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token.value), "OpenProcessToken");
    std::vector<BYTE> user_storage;
    std::vector<BYTE> restricted_storage;
    PSID account_sid = token_sid(token.value, TokenUser, user_storage);
    PSID workspace_sid = token_sid(token.value, TokenRestrictedSids, restricted_storage);
    const std::string workspace_text = sid_text(workspace_sid);
    std::printf("SECTION_A workspace_sid=%s desired=0x%08lX\n", workspace_text.c_str(),
        static_cast<unsigned long>(kExactAccess));

    PACL initial_acl = nullptr;
    SECURITY_ATTRIBUTES security = initial_security_attributes(account_sid, &initial_acl);
    LocalMemory initial_acl_memory(reinterpret_cast<HLOCAL>(initial_acl));
    DWORD creation_error = 0;
    Handle mapping = create_fresh_mapping(object_name, &security, &creation_error);
    require(creation_error != ERROR_ALREADY_EXISTS, "primary section object was not newly created");
    const std::string account_text = sid_text(account_sid);
    std::printf("SECTION_A object=%s creation_last_error=%lu fresh=1\n",
        utf8_text(object_name.c_str()).c_str(), creation_error);

    SecuritySnapshot original = read_security(mapping.value);
    require(original.aces.size() == 4, "initial DACL must contain exactly its four explicit MSYS-equivalent ACEs");
    for (size_t i = 0; i < original.aces.size(); ++i) {
        const auto& ace = original.aces[i];
        std::printf("SECTION_A dacl_before ace[%zu] type=%u mask=0x%08lX sid=%s\n", i,
            static_cast<unsigned>(ace.type), static_cast<unsigned long>(ace.mask), ace.sid.c_str());
    }
    std::array<BYTE, SECURITY_MAX_SID_SIZE> admins_storage{};
    std::array<BYTE, SECURITY_MAX_SID_SIZE> system_storage{};
    std::array<BYTE, SECURITY_MAX_SID_SIZE> world_storage{};
    const std::string admins_text = sid_text(well_known_sid(WinBuiltinAdministratorsSid, admins_storage));
    const std::string system_text = sid_text(well_known_sid(WinLocalSystemSid, system_storage));
    const std::string world_text = sid_text(well_known_sid(WinWorldSid, world_storage));
    auto require_full_access = [&](const std::string& sid, const char* label) {
        const ACCESS_MASK mask = allow_ace_mask(original, sid);
        require(mask == GENERIC_ALL || mask == kSectionAllAccess,
            std::string(label) + " must retain GENERIC_ALL/SECTION_ALL_ACCESS");
    };
    require_full_access(account_text, "sandbox account");
    require_full_access(admins_text, "Administrators");
    require_full_access(system_text, "SYSTEM");
    require(allow_ace_mask(original, world_text) == SECTION_MAP_READ,
        "Everyone must receive SECTION_MAP_READ only");

    NtCreateSectionFn create = nt_create_section();
    require_collision_without_open_if(create, object_name, workspace_sid, original, mapping.value);
    HANDLE opened = nullptr;
    NTSTATUS baseline = open_exact_section(create, object_name, &opened);
    require_denied(baseline, opened, "baseline_status");

    grant_workspace_mask(mapping.value, workspace_sid, kReadWriteQuery, original, workspace_text);
    opened = nullptr;
    NTSTATUS narrow = open_exact_section(create, object_name, &opened);
    require_denied(narrow, opened, "narrow_status");
    std::printf("SECTION_A narrow_grant=0x%08lX retry_status=0x%08lX\n",
        static_cast<unsigned long>(kReadWriteQuery), static_cast<unsigned long>(narrow));

    grant_workspace_mask(mapping.value, workspace_sid, kExactAccess, original, workspace_text);
    opened = nullptr;
    NTSTATUS exact = open_exact_section(create, object_name, &opened);
    std::printf("SECTION_A exact_grant=0x%08lX retry_success=%u retry_status=0x%08lX\n",
        static_cast<unsigned long>(kExactAccess), static_cast<unsigned>(exact >= 0),
        static_cast<unsigned long>(exact));
    require(exact >= 0, "exact workspace SID ACE did not permit the unchanged NtCreateSection call");
    if (opened) CloseHandle(opened);

    test_candidate_mask(object_name, L".candidate-D0007", 0x000D0007, &security,
        workspace_sid, workspace_text, create);
    test_candidate_mask(object_name, L".candidate-B0007", 0x000B0007, &security,
        workspace_sid, workspace_text, create);
    test_candidate_mask(object_name, L".candidate-70007", 0x00070007, &security,
        workspace_sid, workspace_text, create);
    test_candidate_mask(object_name, L".candidate-E0007", 0x000E0007, &security,
        workspace_sid, workspace_text, create);

    ACCESS_MASK minimum = kExactAccess;
    const std::pair<ACCESS_MASK, const wchar_t*> bits[] = {
        {0x00010000, L".minimum-delete"},
        {0x00020000, L".minimum-read-control"},
        {0x00040000, L".minimum-write-dac"},
        {0x00080000, L".minimum-write-owner"},
        {0x00000001, L".minimum-query"},
        {0x00000002, L".minimum-map-write"},
        {0x00000004, L".minimum-map-read"},
    };
    for (const auto& [bit, suffix] : bits) {
        if ((minimum & bit) == 0) continue;
        const ACCESS_MASK trial = minimum & ~bit;
        const NTSTATUS status = test_candidate_mask(object_name, suffix, trial, &security,
            workspace_sid, workspace_text, create);
        const bool removed = status >= 0;
        if (removed) minimum = trial;
        std::printf("SECTION_A minimum_step=0x%08lX trial=0x%08lX status=0x%08lX decision=%s retained=0x%08lX\n",
            static_cast<unsigned long>(bit), static_cast<unsigned long>(trial),
            static_cast<unsigned long>(status), removed ? "remove" : "restore",
            static_cast<unsigned long>(minimum));
    }
    std::printf("SECTION_A minimum_compat_grant=0x%08lX desired=0x%08lX\n",
        static_cast<unsigned long>(minimum), static_cast<unsigned long>(kExactAccess));

    std::fflush(stdout);
    write_marker(ready_path, workspace_text);
    wait_for_release(release_path);
    std::printf("SECTION_A released=1\n");
    return 0;
}

int open_probe(const std::wstring& object_name) {
    Handle token;
    require_win(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token.value), "OpenProcessToken");
    std::vector<BYTE> restricted_storage;
    PSID workspace_sid = token_sid(token.value, TokenRestrictedSids, restricted_storage);
    const std::string workspace_text = sid_text(workspace_sid);
    NtOpenSectionFn open = nt_open_section();
    HANDLE read_handle = nullptr;
    NTSTATUS read_status = open_existing_section(open, object_name, SECTION_MAP_READ, &read_handle);
    if (read_handle) CloseHandle(read_handle);
    HANDLE write_handle = nullptr;
    NTSTATUS write_status = open_existing_section(open, object_name, SECTION_MAP_WRITE, &write_handle);
    if (write_handle) CloseHandle(write_handle);
    HANDLE full_handle = nullptr;
    NTSTATUS full_status = open_existing_exact_section(open, object_name, &full_handle);
    if (full_handle) CloseHandle(full_handle);
    std::printf("SECTION_B workspace_sid=%s read_mask=0x%08lX read_status=0x%08lX write_mask=0x%08lX write_status=0x%08lX full_mask=0x%08lX open_status=0x%08lX desired=0x%08lX\n",
        workspace_text.c_str(), static_cast<unsigned long>(SECTION_MAP_READ),
        static_cast<unsigned long>(read_status), static_cast<unsigned long>(SECTION_MAP_WRITE),
        static_cast<unsigned long>(write_status), static_cast<unsigned long>(kExactAccess),
        static_cast<unsigned long>(full_status), static_cast<unsigned long>(kExactAccess));
    require(read_status >= 0, "workspace B could not read the World-readable section");
    require(write_status == kAccessDenied, "workspace B was not denied section write access");
    require(full_status == kAccessDenied, "workspace B was not denied the original exact access mask");
    return 0;
}

} // namespace

int wmain(int argc, wchar_t** argv) {
    try {
        if (argc == 5 && std::wstring(argv[1]) == L"--create") {
            return create_probe(argv[2], argv[3], argv[4]);
        }
        if (argc == 3 && std::wstring(argv[1]) == L"--open") {
            return open_probe(argv[2]);
        }
        std::fprintf(stderr, "usage: section_probe.exe --create Local\\name ready release | --open Local\\name\n");
        return 2;
    } catch (const std::exception& error) {
        std::fprintf(stderr, "SECTION_PROBE_ERROR %s\n", error.what());
        return 3;
    }
}
