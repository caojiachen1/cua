// volume.rs — default render endpoint volume and mute.
//
// Uses Core Audio (IAudioEndpointVolume) so values match the Windows volume
// flyout, including per-app mixers that share the endpoint. A COM apartment is
// initialized per CLI invocation and torn down on drop; failures are explicit,
// never silently reported as 0%.
use anyhow::{anyhow, bail, Result};
use serde_json::json;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};

struct Com {
    /// Whether this guard owns an apartment reference. `RPC_E_CHANGED_MODE`
    /// means the thread already had a different apartment and the call did not
    /// increment anything; dropping a reference we never took would tear down
    /// somebody else's apartment.
    initialized: bool,
}
impl Com {
    fn init() -> Result<Self> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            // S_FALSE means already initialized on this thread; both are usable
            // and both are balanced by CoUninitialize.
            if hr.is_err() {
                // RPC_E_CHANGED_MODE is acceptable when the caller already chose MTA.
                if hr.0 != 0x8001_0106u32 as i32 {
                    return Err(anyhow!("CoInitializeEx failed: {hr:?}"));
                }
                return Ok(Self { initialized: false });
            }
            Ok(Self { initialized: true })
        }
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

fn endpoint() -> Result<IAudioEndpointVolume> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| anyhow!("Core Audio enumerator unavailable: {e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| anyhow!("no default playback device: {e}"))?;
        device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| anyhow!("cannot activate endpoint volume: {e}"))
    }
}

fn scalar_to_percent(v: f32) -> u32 {
    (v.clamp(0.0, 1.0) * 100.0).round() as u32
}

pub fn status() -> Result<serde_json::Value> {
    let _com = Com::init()?;
    let ep = endpoint()?;
    unsafe {
        let level = ep.GetMasterVolumeLevelScalar()?;
        let mute = ep.GetMute()?.as_bool();
        Ok(json!({
            "schema": "cua-volume-v1",
            "ok": true,
            "level": level,
            "percent": scalar_to_percent(level),
            "muted": mute,
        }))
    }
}

pub fn set(level: Option<f32>, mute: Option<bool>) -> Result<serde_json::Value> {
    if level.is_none() && mute.is_none() {
        bail!("pass --level 0..100 and/or --mute/--unmute");
    }
    let _com = Com::init()?;
    let ep = endpoint()?;
    unsafe {
        if let Some(level) = level {
            if !(0.0..=100.0).contains(&level) {
                bail!("--level must be between 0 and 100");
            }
            let v = level / 100.0;
            ep.SetMasterVolumeLevelScalar(v, std::ptr::null())?;
        }
        if let Some(mute) = mute {
            ep.SetMute(mute, std::ptr::null())?;
        }
        let current = ep.GetMasterVolumeLevelScalar()?;
        let muted = ep.GetMute()?.as_bool();
        Ok(json!({
            "schema": "cua-volume-v1",
            "ok": true,
            "level": current,
            "percent": scalar_to_percent(current),
            "muted": muted,
            "changed": true,
        }))
    }
}
