//! The native half of the Fire TV app: the Spotify Connect device (see `connect.rs`) and the AAudio
//! sink it plays through (see `sink.rs`).

mod connect;
mod sink;

use jni::objects::{JObject, JString};
use jni::sys::{jboolean, jint, jstring};
use jni::JNIEnv;

#[no_mangle]
pub extern "system" fn Java_com_domo_led_Librespot_nativeVersion<'local>(
    env: JNIEnv<'local>,
    _this: JObject<'local>,
) -> jstring {
    let version = format!(
        "{} (librespot {})",
        env!("CARGO_PKG_VERSION"),
        librespot_core::version::SEMVER
    );
    match env.new_string(version) {
        Ok(value) => value.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Returns null when the session is up, or the reason it could not start.
#[no_mangle]
pub extern "system" fn Java_com_domo_led_Librespot_nativeStart<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    device_name: JString<'local>,
    tmp_dir: JString<'local>,
) -> jstring {
    let result = (|| -> Result<(), String> {
        let name: String = env
            .get_string(&device_name)
            .map_err(|error| error.to_string())?
            .into();
        let tmp_dir: String = env
            .get_string(&tmp_dir)
            .map_err(|error| error.to_string())?
            .into();
        connect::start(&name, &tmp_dir)
    })();
    match result {
        Ok(()) => std::ptr::null_mut(),
        Err(reason) => match env.new_string(reason) {
            Ok(value) => value.into_raw(),
            Err(_) => std::ptr::null_mut(),
        },
    }
}

/// Null when playback is fine, otherwise the reason it stopped.
#[no_mangle]
pub extern "system" fn Java_com_domo_led_Librespot_nativeFailure<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
) -> jstring {
    match connect::failure() {
        Some(reason) => match env.new_string(reason) {
            Ok(value) => value.into_raw(),
            Err(_) => std::ptr::null_mut(),
        },
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_domo_led_Librespot_nativeStop<'local>(
    _env: JNIEnv<'local>,
    _this: JObject<'local>,
) {
    connect::stop();
}

#[no_mangle]
pub extern "system" fn Java_com_domo_led_Librespot_nativeIsAlive<'local>(
    _env: JNIEnv<'local>,
    _this: JObject<'local>,
) -> jboolean {
    connect::is_alive() as jboolean
}

#[no_mangle]
pub extern "system" fn Java_com_domo_led_Librespot_nativeControl<'local>(
    _env: JNIEnv<'local>,
    _this: JObject<'local>,
    action: jint,
) {
    connect::control(action);
}

#[no_mangle]
pub extern "system" fn Java_com_domo_led_Librespot_nativeIsPlaying<'local>(
    _env: JNIEnv<'local>,
    _this: JObject<'local>,
) -> jboolean {
    connect::is_playing() as jboolean
}
