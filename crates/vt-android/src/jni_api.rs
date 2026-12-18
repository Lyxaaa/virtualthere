//! JNI exports for `dev.virtualthere.server.Native`.
//!
//! Convention: functions returning a `String` return `"error: <message>"` on failure, so the
//! caller can tell them from a busid / JSON object. No panic crosses the FFI boundary.

use std::panic::{AssertUnwindSafe, catch_unwind};

use jni::JNIEnv;
use jni::JavaVM;
use jni::objects::{JClass, JString};
use jni::sys::{JNI_VERSION_1_6, jboolean, jint, jstring};
use serde_json::json;

use crate::engine::Engine;
use crate::logbuf;

fn out(env: &mut JNIEnv<'_>, s: &str) -> jstring {
    env.new_string(s)
        .map(JString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

fn guarded(f: impl FnOnce() -> String) -> String {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|p| {
        let m = p
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".into());
        format!("error: internal panic: {m}")
    })
}

fn read_string(env: &mut JNIEnv<'_>, s: &JString<'_>) -> String {
    env.get_string(s).map(Into::into).unwrap_or_default()
}

#[unsafe(no_mangle)]
pub extern "system" fn JNI_OnLoad(_vm: JavaVM, _reserved: *mut std::ffi::c_void) -> jint {
    logbuf::init();
    tracing::info!("libvirtualthere {} loaded", env!("CARGO_PKG_VERSION"));
    JNI_VERSION_1_6
}

/// `start(port: Int, allowCsv: String): String` -> `""` on success, `"error: ..."` otherwise.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_virtualthere_server_Native_start<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    port: jint,
    allow_csv: JString<'l>,
) -> jstring {
    let allow = read_string(&mut env, &allow_csv);
    let r = guarded(|| match u16::try_from(port) {
        Ok(p) => match Engine::global().start(p, &allow) {
            Ok(()) => String::new(),
            Err(e) => format!("error: {e}"),
        },
        Err(_) => "error: port must be 1..=65535".to_string(),
    });
    out(&mut env, &r)
}

/// `stop()`
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_virtualthere_server_Native_stop<'l>(
    _env: JNIEnv<'l>,
    _class: JClass<'l>,
) {
    let _ = guarded(|| {
        Engine::global().stop();
        String::new()
    });
}

/// `addDevice(fd: Int, label: String): String` -> busid, or `"error: ..."`. The fd is duplicated.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_virtualthere_server_Native_addDevice<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    fd: jint,
    label: JString<'l>,
) -> jstring {
    let label = read_string(&mut env, &label);
    let r = guarded(|| match Engine::global().add_device(fd, &label) {
        Ok(busid) => busid,
        Err(e) => format!("error: {e}"),
    });
    out(&mut env, &r)
}

/// `removeDevice(busid: String): Boolean`
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_virtualthere_server_Native_removeDevice<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    busid: JString<'l>,
) -> jboolean {
    let busid = read_string(&mut env, &busid);
    let r = guarded(|| Engine::global().remove_device(&busid).to_string());
    jboolean::from(r == "true")
}

/// `statusJson(): String`
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_virtualthere_server_Native_statusJson<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
) -> jstring {
    let r = guarded(|| Engine::global().status_json());
    let r = if r.starts_with("error:") {
        json!({ "error": r }).to_string()
    } else {
        r
    };
    out(&mut env, &r)
}

/// `diagnose(fd: Int): String` -> JSON report.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_virtualthere_server_Native_diagnose<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    fd: jint,
) -> jstring {
    let r = guarded(|| Engine::global().diagnose(fd, false));
    let r = if r.starts_with("error:") {
        json!({ "error": r }).to_string()
    } else {
        r
    };
    out(&mut env, &r)
}

/// `diagnoseWith(fd: Int, setAlt0: Boolean): String` -> JSON report, optionally also running
/// `SETINTERFACE` to alternate setting 0 on every interface.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_virtualthere_server_Native_diagnoseWith<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    fd: jint,
    set_alt0: jboolean,
) -> jstring {
    let r = guarded(|| Engine::global().diagnose(fd, set_alt0 != 0));
    let r = if r.starts_with("error:") {
        json!({ "error": r }).to_string()
    } else {
        r
    };
    out(&mut env, &r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panics_are_turned_into_error_strings() {
        let s = guarded(|| panic!("todo!() in vt-server"));
        assert!(s.starts_with("error: internal panic"), "{s}");
        assert!(s.contains("todo!()"));
        assert_eq!(guarded(|| "ok".into()), "ok");
    }
}
