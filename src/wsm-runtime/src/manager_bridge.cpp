// The C++ that WSM Manager (Rust, src/wsm-manager) shares with wsmd, behind a plain C interface:
// the WSM folder, who owns wsmd's port, the runtime password and the main log.
// Paths and texts are the same bytes the C++ side uses; outputs are cut to the buffer.
#include "wsm/event_log.hpp"
#include "wsm/paths.hpp"
#include "wsm/runtime_password.hpp"
#include "wsm/service_port.hpp"

#include <cstring>
#include <string>

namespace {
void put(char* out, size_t size, const std::string& value) { strncpy_s(out, size, value.c_str(), _TRUNCATE); }

// No C++ exception may reach Rust.
template <typename F> bool guarded(char* error, size_t size, F&& f) {
    std::string message;
    bool ok = false;
    try { ok = f(message); }
    catch (...) {
        message = "The password change stopped unexpectedly. Check the runtime and any pending password file before retrying.";
    }
    if (!ok) put(error, size, message);
    return ok;
}
}  // namespace

extern "C" {

void wsm_bridge_root(char* out, size_t size) {
    try { put(out, size, wsm::core::resolve_wsm_root()); } catch (...) { put(out, size, "C:\\WSM"); }
}

bool wsm_bridge_service_listening() {
    try { return wsm::runtime::service_listening(); } catch (...) { return false; }
}

// Empty when no other program is on the port.
void wsm_bridge_port_conflict(wchar_t* out, size_t size) {
    out[0] = 0;
    try { wcsncpy_s(out, size, wsm::runtime::port_conflict_message().c_str(), _TRUNCATE); } catch (...) {}
}

bool wsm_bridge_password_pending(const char* root) {
    try { return wsm::runtime::runtime_password_pending(root); } catch (...) { return false; }
}

bool wsm_bridge_password_reconcile(const char* root, char* error, size_t size) {
    return guarded(error, size, [&](std::string& e) { return wsm::runtime::reconcile_runtime_password(root, e); });
}

// `out` gets the password, or the error when it returns false.
bool wsm_bridge_password_read(const char* root, char* out, size_t size) {
    return guarded(out, size, [&](std::string& e) {
        std::string password;
        if (!wsm::runtime::read_runtime_password(root, password, e)) return false;
        put(out, size, password);
        return true;
    });
}

bool wsm_bridge_password_change(const char* root, const char* password, char* error, size_t size) {
    return guarded(error, size, [&](std::string& e) { return wsm::runtime::change_runtime_password(root, password, e); });
}

void wsm_bridge_log_error(const char* root, const char* text) {
    try { wsm::core::log_event(root, wsm::core::LogLevel::Error, "window", text); } catch (...) {}
}

}  // extern "C"
