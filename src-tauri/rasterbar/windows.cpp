// Windows platform primitives used by the same torrent worker as Unix.
// The small bootstrap process only launches the low-privilege worker and waits.
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <iphlpapi.h>
#include <ras.h>
#include <raserror.h>
#include <userenv.h>
#include <aclapi.h>
#include <sddl.h>
#include <objbase.h>
#include <filesystem>
#include <algorithm>
#include <array>
#include <cstring>
#include <memory>
#include <stdexcept>
#include <string>
#include <vector>
namespace {
void require(bool ok) {
    if (!ok)
        throw std::runtime_error("Windows worker isolation failed");
}
struct Handle {
    HANDLE h = nullptr;
    ~Handle() {
        if (h && h != INVALID_HANDLE_VALUE)
            CloseHandle(h);
    }
};
struct Sid {
    PSID p = nullptr;
    ~Sid() {
        if (p)
            FreeSid(p);
    }
};
struct Local {
    void *p = nullptr;
    ~Local() { LocalFree(p); }
};
struct Attributes {
    std::vector<unsigned char> buffer;
    LPPROC_THREAD_ATTRIBUTE_LIST list = nullptr;
    explicit Attributes(DWORD count) {
        SIZE_T size = 0;
        InitializeProcThreadAttributeList(nullptr, count, 0, &size);
        buffer.resize(size);
        list = reinterpret_cast<LPPROC_THREAD_ATTRIBUTE_LIST>(buffer.data());
        require(InitializeProcThreadAttributeList(list, count, 0, &size));
    }
    ~Attributes() { DeleteProcThreadAttributeList(list); }
    void set(DWORD_PTR attribute, void *value, SIZE_T size) {
        require(UpdateProcThreadAttribute(list, 0, attribute, value, size, nullptr, nullptr));
    }
};
void grant(std::wstring const &path, PSID sid, DWORD access, DWORD inherit) {
    PACL old_acl = nullptr;
    PSECURITY_DESCRIPTOR descriptor = nullptr;
    require(GetNamedSecurityInfoW(path.c_str(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, nullptr,
                                  nullptr, &old_acl, nullptr, &descriptor) == ERROR_SUCCESS);
    Local old{descriptor};
    EXPLICIT_ACCESSW ea{};
    ea.grfAccessPermissions = access;
    ea.grfAccessMode = GRANT_ACCESS;
    ea.grfInheritance = inherit;
    ea.Trustee.TrusteeForm = TRUSTEE_IS_SID;
    ea.Trustee.ptstrName = reinterpret_cast<LPWSTR>(sid);
    PACL acl = nullptr;
    require(SetEntriesInAclW(1, &ea, old_acl, &acl) == ERROR_SUCCESS);
    Local owned{acl};
    require(SetNamedSecurityInfoW(const_cast<LPWSTR>(path.c_str()), SE_FILE_OBJECT,
                                  DACL_SECURITY_INFORMATION, nullptr, nullptr, acl,
                                  nullptr) == ERROR_SUCCESS);
}
std::wstring guid_text(GUID const &guid) {
    wchar_t buf[40]{};
    require(StringFromGUID2(guid, buf, 40) > 0);
    return buf;
}
MIB_IF_ROW2 route(char const *ip) {
    SOCKADDR_IN dest{};
    dest.sin_family = AF_INET;
    require(InetPtonA(AF_INET, ip, &dest.sin_addr) == 1);
    DWORD index = 0;
    require(GetBestInterfaceEx(reinterpret_cast<sockaddr *>(&dest), &index) == NO_ERROR);
    MIB_IF_ROW2 row{};
    row.InterfaceIndex = index;
    require(GetIfEntry2(&row) == NO_ERROR && row.OperStatus == IfOperStatusUp);
    return row;
}
bool active_vpn(MIB_IF_ROW2 const &row) {
    if (row.InterfaceAndOperStatusFlags.HardwareInterface)
        return false;
    // The signed WireGuardNT driver registers this interface description.
    if (row.Type == IF_TYPE_PROP_VIRTUAL &&
        std::wstring(row.Description).find(L"WireGuard Tunnel") == 0)
        return true;
    DWORD size = sizeof(RASCONNW), count = 0;
    std::vector<RASCONNW> rows(1);
    rows[0].dwSize = sizeof(RASCONNW);
    DWORD err = RasEnumConnectionsW(rows.data(), &size, &count);
    if (err == ERROR_BUFFER_TOO_SMALL) {
        rows.resize(size / sizeof(RASCONNW));
        rows[0].dwSize = sizeof(RASCONNW);
        err = RasEnumConnectionsW(rows.data(), &size, &count);
    }
    if (err != ERROR_SUCCESS)
        return false;
    for (DWORD i = 0; i < count; ++i) {
        if (std::memcmp(&rows[i].luid, &row.InterfaceLuid, sizeof(LUID)) != 0 ||
            _wcsicmp(rows[i].szDeviceType, RASDT_Vpn) != 0)
            continue;
        RASCONNSTATUSW state{};
        state.dwSize = sizeof(state);
        if (RasGetConnectStatusW(rows[i].hrasconn, &state) == ERROR_SUCCESS &&
            state.rasconnstate == RASCS_Connected)
            return true;
    }
    return false;
}
} // namespace
// A canonical GUID is passed to Rasterbar. DNS and API sockets use the same interface index.
extern "C" int rb_win_route(bool loopback, bool bypass, char *guid, unsigned long *idx) noexcept {
    try {
        auto row = route(loopback ? "127.0.0.1" : "1.1.1.1");
        if (!loopback && !bypass)
            require(row.InterfaceIndex == route("208.67.222.222").InterfaceIndex &&
                    active_vpn(row));
        ULONG bytes = 0;
        constexpr ULONG flags =
            GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        require(GetAdaptersAddresses(AF_INET, flags, nullptr, nullptr, &bytes) ==
                ERROR_BUFFER_OVERFLOW);
        std::vector<unsigned char> storage(bytes);
        auto adapters = reinterpret_cast<IP_ADAPTER_ADDRESSES *>(storage.data());
        require(GetAdaptersAddresses(AF_INET, flags, nullptr, adapters, &bytes) == NO_ERROR);
        auto canonical = guid_text(row.InterfaceGuid);
        std::string expected(canonical.begin(), canonical.end());
        while (adapters && adapters->IfIndex != row.InterfaceIndex)
            adapters = adapters->Next;
        require(adapters && adapters->AdapterName && expected.size() == 38 &&
                _stricmp(expected.c_str(), adapters->AdapterName) == 0);
        // Rasterbar compares device names case-sensitively when enumerating listeners.
        std::memcpy(guid, adapters->AdapterName, 39);
        *idx = row.InterfaceIndex;
        return 0;
    } catch (...) {
        return -1;
    }
}
extern "C" bool rb_confined() noexcept {
    Handle token;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token.h))
        return false;
    DWORD value = 0, size = 0;
    return GetTokenInformation(token.h, TokenIsLessPrivilegedAppContainer, &value, sizeof(value),
                               &size) &&
           value != 0;
}
extern "C" int rb_launch(bool writable, bool check) noexcept {
    try {
        GUID unique{};
        require(SUCCEEDED(CoCreateGuid(&unique)));
        std::wstring name = L"Napstr.Torrent." + guid_text(unique).substr(1, 36);
        Sid sid;
        require(SUCCEEDED(DeriveAppContainerSidFromAppContainerName(name.c_str(), &sid.p)));
        auto stage = std::filesystem::current_path();
        // Apply ACLs only to a dedicated job directory created by the host.
        require(stage.filename().wstring().rfind(L".napstr-torrent-", 0) == 0);
        for (auto const &item : std::filesystem::directory_iterator(stage)) {
            auto name = item.path().filename().wstring();
            bool seed = name.rfind(L"seed-", 0) == 0 && name.size() > 5 &&
                        name.find_first_not_of(L"0123456789", 5) == std::wstring::npos;
            auto attrs = GetFileAttributesW(item.path().c_str());
            require((name == L"pieces.db" || seed) && attrs != INVALID_FILE_ATTRIBUTES &&
                    !(attrs & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)) &&
                    std::filesystem::hard_link_count(item.path()) == 1);
        }
        // Copy the worker into this job so per-job permissions never modify the installation.
        auto image = stage / L"napstr-confined.exe";
        std::vector<wchar_t> source(32768);
        require(GetModuleFileNameW(nullptr, source.data(), DWORD(source.size())) > 0);
        require(CopyFileW(source.data(), image.c_str(), TRUE));
        auto access = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
        if (writable)
            access |= FILE_GENERIC_WRITE | DELETE;
        grant(stage.wstring(), sid.p, access, SUB_CONTAINERS_AND_OBJECTS_INHERIT);
        // A copied executable or seed may retain a protected DACL. Grant access
        // explicitly on these private copies as well as on new staging files.
        for (auto const &item : std::filesystem::directory_iterator(stage))
            grant(item.path().wstring(), sid.p,
                  FILE_GENERIC_READ | (item.path() == image ? FILE_GENERIC_EXECUTE : 0),
                  NO_INHERITANCE);
        if (writable) {
            PSECURITY_DESCRIPTOR sd = nullptr;
            require(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                L"S:(ML;OICI;NW;;;LW)", SDDL_REVISION_1, &sd, nullptr));
            Local label{sd};
            BOOL present, def;
            PACL sacl = nullptr;
            require(GetSecurityDescriptorSacl(sd, &present, &sacl, &def) && present);
            auto path = stage.wstring();
            require(SetNamedSecurityInfoW(path.data(), SE_FILE_OBJECT, LABEL_SECURITY_INFORMATION,
                                          nullptr, nullptr, nullptr, sacl) == ERROR_SUCCESS);
        }
        std::array<BYTE, SECURITY_MAX_SID_SIZE> internet{}, lan{};
        DWORD len = DWORD(internet.size());
        require(CreateWellKnownSid(WinCapabilityInternetClientServerSid, nullptr, internet.data(),
                                   &len));
        len = DWORD(lan.size());
        require(CreateWellKnownSid(WinCapabilityPrivateNetworkClientServerSid, nullptr, lan.data(),
                                   &len));
        SID_AND_ATTRIBUTES caps[] = {{internet.data(), SE_GROUP_ENABLED},
                                     {lan.data(), SE_GROUP_ENABLED}};
        SECURITY_CAPABILITIES security{sid.p, caps, 2, 0};
        Attributes attrs(3);
        attrs.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &security, sizeof(security));
        DWORD opt_out = PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT;
        attrs.set(PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY, &opt_out, sizeof(opt_out));
        HANDLE pipes[] = {GetStdHandle(STD_INPUT_HANDLE), GetStdHandle(STD_OUTPUT_HANDLE),
                          GetStdHandle(STD_ERROR_HANDLE)};
        for (HANDLE h : pipes)
            require(SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT));
        attrs.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, pipes, sizeof(pipes));
        STARTUPINFOEXW si{};
        si.StartupInfo.cb = sizeof(si);
        si.lpAttributeList = attrs.list;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = pipes[0];
        si.StartupInfo.hStdOutput = pipes[1];
        si.StartupInfo.hStdError = pipes[2];
        Handle job{CreateJobObjectW(nullptr, nullptr)};
        require(job.h != nullptr);
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits{};
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        require(SetInformationJobObject(job.h, JobObjectExtendedLimitInformation, &limits,
                                        sizeof(limits)));
        std::wstring cmd = L"\"" + image.wstring() + L"\" --confined";
        if (check)
            cmd += L" --check-sandbox";
        PROCESS_INFORMATION pi{};
        require(CreateProcessW(image.c_str(), cmd.data(), nullptr, nullptr, TRUE,
                               EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_NO_WINDOW,
                               nullptr, stage.c_str(), &si.StartupInfo, &pi));
        Handle process{pi.hProcess}, thread{pi.hThread};
        if (!AssignProcessToJobObject(job.h, process.h)) {
            TerminateProcess(process.h, 1);
            return 1;
        }
        require(ResumeThread(thread.h) != DWORD(-1));
        require(WaitForSingleObject(process.h, INFINITE) == WAIT_OBJECT_0);
        DWORD result = 1;
        require(GetExitCodeProcess(process.h, &result));
        return int(result);
    } catch (...) {
        return 1;
    }
}
extern "C" bool rb_win_bind(uintptr_t socket, char const *expected, bool bypass) noexcept {
    char current[39]{};
    unsigned long index = 0;
    if (rb_win_route(false, bypass, current, &index) != 0 || std::strcmp(expected, current) != 0)
        return false;
    DWORD outgoing = htonl(index);
    return setsockopt(socket, IPPROTO_IP, IP_UNICAST_IF, reinterpret_cast<char *>(&outgoing),
                      sizeof(outgoing)) == 0;
}
