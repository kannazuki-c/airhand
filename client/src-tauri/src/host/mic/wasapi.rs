//! Windows 的录音设备（WASAPI 的端点）。虚拟麦克风（见 [`super::usb`]）插上之后，Windows 过一会儿才发布它的录音设备；
//! 用户也可能在声音设置里停用了它。
//!
//! 按接口名找（`PKEY_DeviceInterface_FriendlyName`，USB 麦克风的就是它的产品名），不按显示名：显示名前面的"麦克风"
//! 随系统语言变。

use anyhow::{Context, Result};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, STGM_READ,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::GUID;

/// 设备的接口名（`PKEY_DeviceInterface_FriendlyName`，不随系统语言变）
const PKEY_DEVICE_INTERFACE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x026e516e_b814_414b_83cd_856d6fef4822),
    pid: 2,
};

/// 一个录音设备现在怎么样
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Endpoint {
    /// 程序可以选它录音
    Active,
    /// 在声音设置里停用了
    Disabled,
    /// 没有（还没发布、拔掉了）
    Missing,
}

/// 接口名是 `name` 的录音设备现在怎么样
pub(crate) fn capture_endpoint(name: &str) -> Result<Endpoint> {
    unsafe {
        let en = enumerator()?;
        Ok(match find_capture(&en, name)? {
            None => Endpoint::Missing,
            Some(d) if d.GetState()? == DEVICE_STATE_ACTIVE => Endpoint::Active,
            Some(_) => Endpoint::Disabled,
        })
    }
}

unsafe fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe {
        // 每个线程都要初始化 COM（重复调用没关系）
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .context("can't create MMDeviceEnumerator")
    }
}

/// 接口名是 `name` 的录音设备：用着的优先，其次是停用了的
unsafe fn find_capture(en: &IMMDeviceEnumerator, name: &str) -> Result<Option<IMMDevice>> {
    unsafe {
        let all = en.EnumAudioEndpoints(
            eCapture,
            DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_DISABLED.0),
        )?;
        let mut disabled = None;
        for i in 0..all.GetCount()? {
            let Ok(device) = all.Item(i) else { continue };
            let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
                continue;
            };
            if !string_prop(&store, &PKEY_DEVICE_INTERFACE_FRIENDLY_NAME)
                .is_some_and(|n| same_name(&n, name))
            {
                continue;
            }
            if device.GetState()? == DEVICE_STATE_ACTIVE {
                return Ok(Some(device));
            }
            disabled = Some(device);
        }
        Ok(disabled)
    }
}

/// 这个录音设备是不是 Airhand 自己的虚拟麦克风（里面是控制端的声音：通话时不能录它，见 `host::call`）
pub(crate) fn is_virtual_mic(device: &IMMDevice) -> bool {
    unsafe {
        device.OpenPropertyStore(STGM_READ).is_ok_and(|store| {
            string_prop(&store, &PKEY_DEVICE_INTERFACE_FRIENDLY_NAME)
                .is_some_and(|n| same_name(&n, super::usb::NAME))
        })
    }
}

/// `found` 是不是 `name`：Windows 给重名的设备加上"2- "这样的前缀
fn same_name(found: &str, name: &str) -> bool {
    found == name
        || found
            .strip_suffix(name)
            .and_then(|p| p.strip_suffix("- "))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

unsafe fn string_prop(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    unsafe {
        let mut v = store.GetValue(key).ok()?;
        let s = (v.Anonymous.Anonymous.vt == VT_LPWSTR)
            .then(|| v.Anonymous.Anonymous.Anonymous.pwszVal.to_string().ok())
            .flatten();
        let _ = PropVariantClear(&mut v);
        s
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use airhand_proto::media::AUDIO_SAMPLE_RATE;

    #[test]
    fn names_with_a_number_from_windows_match() {
        let name = "Airhand Microphone";
        assert!(same_name("Airhand Microphone", name));
        assert!(same_name("2- Airhand Microphone", name));
        assert!(same_name("12- Airhand Microphone", name));
        assert!(!same_name("- Airhand Microphone", name));
        assert!(!same_name("My Airhand Microphone", name));
        assert!(!same_name("x- Airhand Microphone", name));
        assert!(!same_name("Airhand Microphone 2", name));
    }

    /// 从虚拟麦克风的录音设备录音（共享模式，系统换成 48 kHz 单声道 float），像本机的程序那样
    pub(crate) struct Recorder {
        client: IAudioClient,
        capture: IAudioCaptureClient,
    }

    impl Recorder {
        pub(crate) fn open() -> Result<Self> {
            unsafe {
                let name = crate::host::mic::usb::NAME;
                let device = find_capture(&enumerator()?, name)?
                    .filter(|d| d.GetState().ok() == Some(DEVICE_STATE_ACTIVE))
                    .with_context(|| format!("no recording device named {name}"))?;
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                let wave = WAVEFORMATEX {
                    wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
                    nChannels: 1,
                    nSamplesPerSec: AUDIO_SAMPLE_RATE,
                    nAvgBytesPerSec: AUDIO_SAMPLE_RATE * 4,
                    nBlockAlign: 4,
                    wBitsPerSample: 32,
                    cbSize: 0,
                };
                client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    2_000_000,
                    0,
                    &wave,
                    None,
                )?;
                let capture: IAudioCaptureClient = client.GetService()?;
                client.Start()?;
                Ok(Self { client, capture })
            }
        }

        pub(crate) fn read(&mut self, out: &mut Vec<f32>) -> Result<()> {
            unsafe {
                while self.capture.GetNextPacketSize()? > 0 {
                    let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                    self.capture
                        .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                        out.resize(out.len() + frames as usize, 0.0);
                    } else {
                        let s = std::slice::from_raw_parts(data.cast::<f32>(), frames as usize);
                        out.extend_from_slice(s);
                    }
                    self.capture.ReleaseBuffer(frames)?;
                }
                Ok(())
            }
        }
    }

    impl Drop for Recorder {
        fn drop(&mut self) {
            unsafe {
                let _ = self.client.Stop();
            }
        }
    }
}
