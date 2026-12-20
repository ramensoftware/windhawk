//! End-to-end C ABI integration smoke test for `windhawk_core.dll`.
//!
//! Loads the freshly compiled `cdylib` via `libloading`, asserts the ABI and
//! contract gates, exercises `WhCoreInvokeStateless`, creates a real portable
//! session against a temporary Windhawk root, invokes `getCoreInfo` and
//! `listInstalledMods`, destroys the session, and verifies zero leaked C
//! strings via `WhCoreDebugGetLiveStringCount` in debug builds.

use std::ffi::{CStr, CString, c_char, c_void};
use std::fs;
use std::path::PathBuf;
use std::ptr;

use libloading::{Library, Symbol};
use serde_json::{Value, json};
use tempfile::TempDir;

#[repr(C)]
struct WhCoreSession {
    _private: [u8; 0],
}

type LogCb = extern "C" fn(*mut c_void, i32, *const c_char);
type EventCb = extern "C" fn(*mut c_void, u64, *const c_char);

type GetAbiVersionFn = unsafe extern "C" fn() -> i32;
type GetInfoJsonFn = unsafe extern "C" fn() -> *mut c_char;
type SessionCreateFn = unsafe extern "C" fn(
    *const c_char,
    Option<LogCb>,
    *mut c_void,
    Option<EventCb>,
    *mut c_void,
    *mut *mut WhCoreSession,
    *mut *mut c_char,
) -> i32;
type SessionDestroyFn = unsafe extern "C" fn(*mut WhCoreSession);
type InvokeFn = unsafe extern "C" fn(*mut WhCoreSession, *const c_char) -> *mut c_char;
type InvokeStatelessFn = unsafe extern "C" fn(*const c_char) -> *mut c_char;
type FreeFn = unsafe extern "C" fn(*mut c_char);
type DebugLiveStringsFn = unsafe extern "C" fn() -> i64;

fn built_cdylib_path() -> PathBuf {
    // Support both classic Cargo (`target/<profile>/deps/<test>.exe`) and newer
    // build-dir layouts (`target/<profile>/build/<pkg>/<hash>/out/<test>.exe`)
    // by walking ancestors from the test binary up to `target/<profile>`.
    let exe = std::env::current_exe().expect("test executable path");
    for ancestor in exe.ancestors().skip(1) {
        let candidate = ancestor.join("windhawk_core.dll");
        if candidate.is_file() {
            return candidate;
        }
    }
    let workspace_fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .join("target")
        .join("debug")
        .join("windhawk_core.dll");
    assert!(
        workspace_fallback.is_file(),
        "expected compiled cdylib at {} (run `cargo build -p windhawk-core-ffi` first)",
        workspace_fallback.display()
    );
    workspace_fallback
}

fn take_owned_c_string(ptr: *mut c_char, free: &Symbol<'_, FreeFn>) -> String {
    assert!(!ptr.is_null(), "DLL returned unexpected null char*");
    // SAFETY: `ptr` is a non-null, NUL-terminated UTF-8 string allocated by
    // `windhawk_core.dll` and freed immediately after copying into `String`.
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .expect("DLL output is valid UTF-8")
        .to_owned();
    // SAFETY: `ptr` was returned by `windhawk_core.dll` and has not been freed.
    unsafe { free(ptr) };
    text
}

fn write_minimal_portable_root(root: &TempDir) {
    let ini = "[Storage]\r\nPortable=1\r\nAppDataPath=AppData\r\nEnginePath=Engine\r\nCompilerPath=Compiler\r\nUIPath=UI\r\n";
    fs::write(root.path().join("windhawk.ini"), ini).expect("write windhawk.ini");
    fs::create_dir_all(root.path().join("AppData")).expect("create AppData");
    fs::create_dir_all(root.path().join("Engine")).expect("create Engine");
}

#[test]
fn c_abi_smoke_lifecycle_and_zero_string_leaks() {
    let dll_path = built_cdylib_path();
    // SAFETY: `dll_path` points to the freshly built `windhawk_core.dll` cdylib.
    let lib = unsafe { Library::new(&dll_path) }.expect("load windhawk_core.dll");

    // SAFETY: all symbol signatures match `include/windhawk-core.h`.
    let get_abi: Symbol<'_, GetAbiVersionFn> =
        unsafe { lib.get(b"WhCoreGetAbiVersion\0") }.expect("WhCoreGetAbiVersion");
    // SAFETY: signature matches `include/windhawk-core.h`.
    let get_info: Symbol<'_, GetInfoJsonFn> =
        unsafe { lib.get(b"WhCoreGetInfoJson\0") }.expect("WhCoreGetInfoJson");
    // SAFETY: signature matches `include/windhawk-core.h`.
    let create_session: Symbol<'_, SessionCreateFn> =
        unsafe { lib.get(b"WhCoreSessionCreate\0") }.expect("WhCoreSessionCreate");
    // SAFETY: signature matches `include/windhawk-core.h`.
    let destroy_session: Symbol<'_, SessionDestroyFn> =
        unsafe { lib.get(b"WhCoreSessionDestroy\0") }.expect("WhCoreSessionDestroy");
    // SAFETY: signature matches `include/windhawk-core.h`.
    let invoke: Symbol<'_, InvokeFn> =
        unsafe { lib.get(b"WhCoreInvoke\0") }.expect("WhCoreInvoke");
    // SAFETY: signature matches `include/windhawk-core.h`.
    let invoke_stateless: Symbol<'_, InvokeStatelessFn> =
        unsafe { lib.get(b"WhCoreInvokeStateless\0") }.expect("WhCoreInvokeStateless");
    // SAFETY: signature matches `include/windhawk-core.h`.
    let free_str: Symbol<'_, FreeFn> = unsafe { lib.get(b"WhCoreFree\0") }.expect("WhCoreFree");

    // 1. ABI version & static info gate.
    // SAFETY: pure C-ABI query with no preconditions.
    let abi_version = unsafe { get_abi() };
    assert_eq!(abi_version, 2);

    // SAFETY: returns a freshly allocated JSON string freed via `WhCoreFree`.
    let info_json = take_owned_c_string(unsafe { get_info() }, &free_str);
    let info: Value = serde_json::from_str(&info_json).expect("parse WhCoreGetInfoJson");
    assert_eq!(info["contractVersion"], "0.1.0");

    // 2. Stateless command without a session (`getCompileFlags`).
    let stateless_req = CString::new(
        json!({
            "command": "parseModSource",
            "params": {
                "source": "// ==WindhawkMod==\n// @id smoke-test\n// @name Smoke Test\n// @version 1.0\n// ==/WindhawkMod==\n",
                "language": "en",
                "strict": false
            }
        })
        .to_string(),
    )
    .expect("valid CString");
    // SAFETY: `stateless_req` is a valid NUL-terminated UTF-8 string.
    let stateless_resp = take_owned_c_string(
        unsafe { invoke_stateless(stateless_req.as_ptr()) },
        &free_str,
    );
    let parsed: Value = serde_json::from_str(&stateless_resp).expect("parse stateless envelope");
    assert_eq!(parsed["ok"], true, "stateless response: {parsed}");
    assert_eq!(parsed["result"]["metadata"]["id"], "smoke-test");

    // 3. Full session lifecycle against a temporary portable root.
    let root = TempDir::new().expect("temp portable root");
    write_minimal_portable_root(&root);
    let config = CString::new(
        json!({
            "appRootPath": root.path().to_string_lossy(),
            "hostName": "abi-smoke-test",
            "windhawkVersion": "2.0.0-beta.1"
        })
        .to_string(),
    )
    .expect("valid config CString");

    let mut session: *mut WhCoreSession = ptr::null_mut();
    let mut err_json: *mut c_char = ptr::null_mut();
    // SAFETY: all pointers are valid for the duration of `WhCoreSessionCreate`.
    let rc = unsafe {
        create_session(
            config.as_ptr(),
            None,
            ptr::null_mut(),
            None,
            ptr::null_mut(),
            &mut session,
            &mut err_json,
        )
    };
    if !err_json.is_null() {
        let err = take_owned_c_string(err_json, &free_str);
        panic!("WhCoreSessionCreate failed (rc={rc}): {err}");
    }
    assert_eq!(rc, 0);
    assert!(!session.is_null());

    // 4. Synchronous session invokes (`getCoreInfo` + `listInstalledMods`).
    for (cmd, params) in [
        ("getCoreInfo", json!({})),
        (
            "listInstalledMods",
            json!({ "language": "en", "checkForUpdates": false, "syncProfile": false }),
        ),
    ] {
        let req = CString::new(json!({ "command": cmd, "params": params }).to_string())
            .expect("valid request CString");
        // SAFETY: `session` is live and `req` is valid UTF-8 CString.
        let resp = take_owned_c_string(unsafe { invoke(session, req.as_ptr()) }, &free_str);
        let env: Value = serde_json::from_str(&resp).expect("parse invoke envelope");
        assert_eq!(env["ok"], true, "{cmd} failed: {env}");
    }

    // 5. Clean teardown & leak check (debug builds export WhCoreDebugGetLiveStringCount).
    // SAFETY: `session` was created by `WhCoreSessionCreate` and is destroyed once.
    unsafe { destroy_session(session) };

    // SAFETY: optional debug-only symbol with no arguments.
    if let Ok(live_count) = unsafe { lib.get::<DebugLiveStringsFn>(b"WhCoreDebugGetLiveStringCount\0") } {
        // SAFETY: pure atomic counter query.
        let remaining = unsafe { live_count() };
        assert_eq!(remaining, 0, "FFI string leak detected: {remaining} live strings");
    }
}
