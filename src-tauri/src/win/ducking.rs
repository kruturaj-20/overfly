//! Native Windows COM Background Audio Ducking (`IMMDeviceEnumerator` + `ISimpleAudioVolume`).
//!
//! Inspired by OpenAI's `dictation-ducking.exe`, built directly inside Overfly with zero
//! external helper process: smoothly lowers background app audio (YouTube, Spotify, etc.)
//! while Overfly is listening, never ducks Overfly's own PID, and restores exact original
//! volumes when listening stops or `Escape` interrupts.

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(windows)]
use ::windows::core::Interface;
#[cfg(windows)]
use ::windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioSessionControl2, IAudioSessionEnumerator, IAudioSessionManager2,
    IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
};
#[cfg(windows)]
use ::windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const DEFAULT_DUCK_FACTOR: f32 = 0.22;

static DUCK_LEASES: AtomicUsize = AtomicUsize::new(0);
static SAVED_VOLUMES: Lazy<Mutex<HashMap<String, f32>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// Acquires a reference-counted audio ducking lease. Lowers other processes' audio sessions
/// on the first active lease and returns the number of ducked sessions.
pub fn acquire_duck_lease() -> usize {
    let prev = DUCK_LEASES.fetch_add(1, Ordering::SeqCst);
    if prev == 0 {
        duck_other_sessions(DEFAULT_DUCK_FACTOR)
    } else {
        SAVED_VOLUMES.lock().len()
    }
}

/// Releases one ducking lease; restores original volumes when the last lease drops.
pub fn release_duck_lease() {
    loop {
        let cur = DUCK_LEASES.load(Ordering::SeqCst);
        if cur == 0 {
            return;
        }
        if DUCK_LEASES
            .compare_exchange(cur, cur - 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            if cur == 1 {
                restore_other_sessions();
            }
            return;
        }
    }
}

/// Force-restores all ducked background audio sessions immediately (e.g. on Emergency Stop / drop).
pub fn force_restore_audio() {
    DUCK_LEASES.store(0, Ordering::SeqCst);
    restore_other_sessions();
}

#[cfg(windows)]
fn duck_other_sessions(factor: f32) -> usize {
    let self_pid = std::process::id();
    let mut saved = SAVED_VOLUMES.lock();
    saved.clear();

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(enumerator): Result<IMMDeviceEnumerator, _> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return 0;
        };
        let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, eConsole) else {
            return 0;
        };
        let Ok(mgr) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
            return 0;
        };
        let Ok(session_enum): Result<IAudioSessionEnumerator, _> = mgr.GetSessionEnumerator() else {
            return 0;
        };
        let count = session_enum.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(ctrl) = session_enum.GetSession(i) else {
                continue;
            };
            let Ok(ctrl2): Result<IAudioSessionControl2, _> = ctrl.cast() else {
                continue;
            };
            let pid = ctrl2.GetProcessId().unwrap_or(0);
            if pid == 0 || pid == self_pid {
                continue;
            }
            let Ok(id_pwstr) = ctrl2.GetSessionInstanceIdentifier() else {
                continue;
            };
            let key = id_pwstr.to_string().unwrap_or_else(|_| format!("pid:{pid}:{i}"));
            CoTaskMemFree(Some(id_pwstr.0 as *const std::ffi::c_void));
            let Ok(vol): Result<ISimpleAudioVolume, _> = ctrl.cast() else {
                continue;
            };
            let Ok(current) = vol.GetMasterVolume() else {
                continue;
            };
            if current > 0.08 {
                let target = (current * factor).clamp(0.05, current);
                if vol.SetMasterVolume(target, std::ptr::null()).is_ok() {
                    saved.insert(key, current);
                }
            }
        }
    }
    saved.len()
}

#[cfg(windows)]
fn restore_other_sessions() {
    let saved_map: HashMap<String, f32> = {
        let mut g = SAVED_VOLUMES.lock();
        if g.is_empty() {
            return;
        }
        std::mem::take(&mut *g)
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(enumerator): Result<IMMDeviceEnumerator, _> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return;
        };
        let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, eConsole) else {
            return;
        };
        let Ok(mgr) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
            return;
        };
        let Ok(session_enum): Result<IAudioSessionEnumerator, _> = mgr.GetSessionEnumerator() else {
            return;
        };
        let count = session_enum.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(ctrl) = session_enum.GetSession(i) else {
                continue;
            };
            let Ok(ctrl2): Result<IAudioSessionControl2, _> = ctrl.cast() else {
                continue;
            };
            let Ok(id_pwstr) = ctrl2.GetSessionInstanceIdentifier() else {
                continue;
            };
            let key = id_pwstr.to_string().unwrap_or_default();
            CoTaskMemFree(Some(id_pwstr.0 as *const std::ffi::c_void));
            if let Some(&orig) = saved_map.get(&key) {
                if let Ok(vol) = ctrl.cast::<ISimpleAudioVolume>() {
                    let _ = vol.SetMasterVolume(orig.clamp(0.0, 1.0), std::ptr::null());
                }
            }
        }
    }
}

#[cfg(not(windows))]
fn duck_other_sessions(_factor: f32) -> usize {
    0
}

#[cfg(not(windows))]
fn restore_other_sessions() {}
