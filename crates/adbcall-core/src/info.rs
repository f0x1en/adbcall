//! Facts about the phone (Android version, maker) and its SIM slots.

use crate::{Error, Result};

/// Facts that do not change while the phone is connected.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub struct DeviceInfo {
    /// Android API level, e.g. 33 for Android 13. Decides which system calls are used.
    pub sdk: u32,
    /// Android release, e.g. `13`.
    pub release: String,
    /// Maker in lower case, e.g. `samsung`. Decides vendor-specific paths (SIM contacts).
    pub manufacturer: String,
    /// Model, e.g. `SM-A235F`.
    pub model: String,
    /// Hardware serial (`ro.serialno`), the same over USB and Wi-Fi. Empty if hidden.
    #[cfg_attr(feature = "serde", serde(default))]
    pub hw_serial: String,
}

/// One active SIM.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub struct SimSlot {
    /// Physical slot, from 0.
    pub slot: u32,
    /// Android subscription id; used to pick this SIM for SMS and calls.
    pub sub_id: i32,
    /// Carrier name, e.g. `IR-MCI`.
    pub carrier: String,
    /// SIM country as ISO 3166 code in lower case, e.g. `ir`.
    pub country: String,
    /// Mobile country code + network code, e.g. `432` + `11`.
    pub mcc_mnc: Option<(String, String)>,
    /// SIM state from `gsm.sim.state`, e.g. `LOADED`, `ABSENT`, `PIN_REQUIRED`.
    pub state: String,
    /// Radio technology from `gsm.network.type`, e.g. `LTE`.
    pub network: String,
    /// Signal bars 0 to 4, if known.
    pub level: Option<u8>,
    /// Signal strength in dBm of the primary radio technology, if known.
    pub dbm: Option<i32>,
    /// The phone's default SIM for SMS.
    pub default_sms: bool,
    /// The phone's default SIM for calls.
    pub default_voice: bool,
    /// The phone's default SIM for mobile data.
    pub default_data: bool,
}

/// Parse `getprop` output (`[key]: [value]` lines) into the device facts.
pub(crate) fn parse_device(getprop: &str) -> Result<DeviceInfo> {
    let get = |k: &str| prop(getprop, k).unwrap_or_default();
    let sdk = prop(getprop, "ro.build.version.sdk")
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| Error::Parse("getprop has no numeric ro.build.version.sdk".into()))?;
    Ok(DeviceInfo {
        sdk,
        release: get("ro.build.version.release"),
        manufacturer: get("ro.product.manufacturer").to_lowercase(),
        model: get("ro.product.model"),
        hw_serial: get("ro.serialno"),
    })
}

pub(crate) fn prop(getprop: &str, key: &str) -> Option<String> {
    let prefix = format!("[{key}]: [");
    getprop.lines().find_map(|l| {
        l.strip_prefix(&prefix)?
            .strip_suffix(']')
            .map(str::to_owned)
    })
}

/// Per-slot value of a comma-separated multi-SIM property such as `gsm.sim.state`.
fn slot_prop(getprop: &str, key: &str, slot: u32) -> String {
    prop(getprop, key)
        .and_then(|v| v.split(',').nth(slot as usize).map(str::to_owned))
        .unwrap_or_default()
}

/// Build the SIM list from `dumpsys isub`, `getprop` and `dumpsys telephony.registry`.
pub(crate) fn parse_sims(isub: &str, getprop: &str, registry: &str) -> Result<Vec<SimSlot>> {
    let default = |name: &str| -> Option<i32> {
        let prefix = format!("{name}=");
        isub.lines()
            .find_map(|l| l.trim().strip_prefix(&prefix)?.parse().ok())
    };
    let (sms_sub, voice_sub, data_sub) = (
        default("defaultSmsSubId"),
        default("defaultVoiceSubId"),
        default("defaultDataSubId"),
    );
    let signals = parse_signals(registry);
    let mut sims = Vec::new();
    for entry in active_entries(isub) {
        let f = fields(entry);
        // Android 9 writes `id=1, iccId=...`
        let get = |k: &str| {
            f.iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.trim_end_matches(','))
        };
        let bad = || Error::Parse(format!("bad subscription entry {entry:?}"));
        let sub_id: i32 = get("id").and_then(|v| v.parse().ok()).ok_or_else(bad)?;
        let slot: u32 = get("simSlotIndex")
            .and_then(|v| v.parse().ok())
            .ok_or_else(bad)?;
        let (level, dbm) = signals.get(slot as usize).copied().unwrap_or_default();
        sims.push(SimSlot {
            slot,
            sub_id,
            carrier: get("carrierName")
                .or(get("displayName"))
                .unwrap_or_default()
                .to_owned(),
            country: get("countryIso").unwrap_or_default().to_lowercase(),
            mcc_mnc: get("mcc")
                .zip(get("mnc"))
                .map(|(c, n)| (c.to_owned(), n.to_owned())),
            state: slot_prop(getprop, "gsm.sim.state", slot),
            network: slot_prop(getprop, "gsm.network.type", slot),
            level,
            dbm,
            default_sms: sms_sub == Some(sub_id),
            default_voice: voice_sub == Some(sub_id),
            default_data: data_sub == Some(sub_id),
        });
    }
    sims.sort_by_key(|s| s.slot);
    Ok(sims)
}

/// Entries of the active SIM section (the history below it repeats old states):
/// `ActiveSubInfoList:` with `{id=...}` lines up to Android 13, `Active subscriptions:` with
/// `[SubscriptionInfoInternal: id=...]` lines from Android 14.
fn active_entries(isub: &str) -> Vec<&str> {
    let old = isub
        .lines()
        .skip_while(|l| l.trim() != "ActiveSubInfoList:")
        .skip(1)
        .take_while(|l| !l.starts_with("+++"))
        .filter_map(|l| l.trim().strip_prefix('{')?.strip_suffix('}'));
    let new = isub
        .lines()
        .skip_while(|l| l.trim() != "Active subscriptions:")
        .skip(1)
        .take_while(|l| !l.trim().is_empty())
        .filter_map(|l| {
            l.trim()
                .strip_prefix("[SubscriptionInfoInternal: ")?
                .strip_suffix(']')
        });
    old.chain(new).collect()
}

/// Split `id=2 iccId=X displayName=Vodafone UK carrierName=...` into pairs. A word without
/// `=` (or `key=` where `key` has a space) belongs to the previous value, so names with spaces
/// survive.
fn fields(entry: &str) -> Vec<(&str, String)> {
    let mut out: Vec<(&str, String)> = Vec::new();
    for word in entry.split(' ') {
        match word.split_once('=') {
            Some((k, v)) if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric()) => {
                out.push((k, v.to_owned()));
            }
            _ => {
                if let Some((_, v)) = out.last_mut() {
                    v.push(' ');
                    v.push_str(word);
                }
            }
        }
    }
    out
}

/// `(level, dBm)` per `Phone Id=N` section, in phone id order (phone id = SIM slot).
fn parse_signals(registry: &str) -> Vec<(Option<u8>, Option<i32>)> {
    registry
        .split("Phone Id=")
        .skip(1)
        .map(|section| {
            section
                .lines()
                .find_map(|l| l.trim().strip_prefix("mSignalStrength="))
                .map(parse_signal)
                .unwrap_or_default()
        })
        .collect()
}

/// Level and dBm of the primary technology from one `mSignalStrength=` value.
fn parse_signal(line: &str) -> (Option<u8>, Option<i32>) {
    // primary=CellSignalStrengthLte names the part like `mLte=CellSignalStrengthLte: ...`
    let Some(primary) = line
        .split("primary=")
        .nth(1)
        .map(|p| p.trim_end_matches('}').trim())
    else {
        return (None, None);
    };
    let Some(part) = line
        .split(",m")
        .find(|p| p.contains(&format!("={primary}:")))
    else {
        return (None, None);
    };
    let value = |key: &str| -> Option<i32> {
        part.split_whitespace()
            .find_map(|w| {
                let v = w.strip_prefix(key)?.strip_prefix('=')?;
                let end = v
                    .find(|c: char| c != '-' && !c.is_ascii_digit())
                    .unwrap_or(v.len());
                v[..end].parse().ok()
            })
            .filter(|v| *v != i32::MAX) // 2147483647 means unavailable
    };
    let level = value("level").and_then(|l| u8::try_from(l).ok());
    let dbm = ["rsrp", "ssRsrp", "rscp", "rssi"]
        .iter()
        .find_map(|k| value(k));
    (level, dbm)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic copies of the formats seen on a Samsung phone with Android 13.
    const GETPROP: &str = "\
[gsm.network.type]: [LTE,UNKNOWN]
[gsm.sim.state]: [LOADED,ABSENT]
[ro.build.version.release]: [13]
[ro.build.version.sdk]: [33]
[ro.product.manufacturer]: [samsung]
[ro.product.model]: [SM-TEST1]
[ro.serialno]: [HWFAKE01]
";

    const ISUB: &str = "\
SubscriptionController:
 defaultSubId=2
 defaultDataSubId=7
 defaultVoiceSubId=2
 defaultSmsSubId=2
++++++++++++++++++++++++++++++++
 ActiveSubInfoList:
  {id=2 iccId=X simSlotIndex=0 carrierId=1 displayName=Test Net carrierName=Test Net One nameSource=1 number= mcc=001 mnc=01 countryIso=ir isEmbedded=false}
  {id=7 iccId=X simSlotIndex=1 carrierId=2 displayName=Other carrierName=Other nameSource=1 number= mcc=310 mnc=260 countryIso=US isEmbedded=false}
++++++++++++++++++++++++++++++++
 AllSubInfoList:
  {id=9 iccId=X simSlotIndex=-1 carrierName=Old}
++++++++++++++++++++++++++++++++
2026-01-01T00:00:00.000000 - Active subscription info list changed. [{id=2 iccId=X simSlotIndex=0 carrierName=No service}]
";

    const REGISTRY: &str = "\
  Phone Id=0
    mCallState=0
    mSignalStrength=SignalStrength:{mCdma=Invalid,mGsm=Invalid,mWcdma=Invalid,mTdscdma=Invalid,mLte=CellSignalStrengthLte: rssi=-51 rsrp=-81 rsrq=-14 rssnr=3 cqi=2147483647 ta=2147483647 level=4 parametersUseForLevel=0,mNr=Invalid,SignalBarInfo{ lteLevel=4 },rat=14,primary=CellSignalStrengthLte}
  Phone Id=1
    mCallState=0
    mSignalStrength=SignalStrength:{mCdma=Invalid,mGsm=Invalid,mWcdma=Invalid,mTdscdma=Invalid,mLte=CellSignalStrengthLte: rssi=2147483647 rsrp=2147483647 rsrq=2147483647 rssnr=2147483647 cqi=2147483647 ta=2147483647 level=0 parametersUseForLevel=0,mNr=Invalid,SignalBarInfo{ lteLevel=0 },rat=14,primary=CellSignalStrengthLte}
";

    #[test]
    fn reads_device_facts() {
        assert_eq!(
            parse_device(GETPROP).unwrap(),
            DeviceInfo {
                sdk: 33,
                release: "13".into(),
                manufacturer: "samsung".into(),
                model: "SM-TEST1".into(),
                hw_serial: "HWFAKE01".into(),
            }
        );
        assert!(matches!(parse_device("[x]: [y]\n"), Err(Error::Parse(_))));
    }

    #[test]
    fn reads_active_sims_with_defaults_and_signal() {
        let sims = parse_sims(ISUB, GETPROP, REGISTRY).unwrap();
        assert_eq!(sims.len(), 2);
        let a = &sims[0];
        assert_eq!((a.slot, a.sub_id), (0, 2));
        assert_eq!(a.carrier, "Test Net One");
        assert_eq!(a.country, "ir");
        assert_eq!(a.mcc_mnc, Some(("001".into(), "01".into())));
        assert_eq!((a.state.as_str(), a.network.as_str()), ("LOADED", "LTE"));
        assert_eq!((a.level, a.dbm), (Some(4), Some(-81)));
        assert!(a.default_sms && a.default_voice && !a.default_data);
        let b = &sims[1];
        assert_eq!((b.slot, b.sub_id, b.country.as_str()), (1, 7, "us"));
        assert_eq!(
            (b.state.as_str(), b.network.as_str()),
            ("ABSENT", "UNKNOWN")
        );
        assert_eq!((b.level, b.dbm), (Some(0), None)); // 2147483647 = unavailable
        assert!(b.default_data && !b.default_sms);
    }

    #[test]
    fn no_active_section_means_no_sims() {
        assert_eq!(
            parse_sims("defaultSmsSubId=-1\n", "", "").unwrap(),
            Vec::new()
        );
    }

    #[test]
    fn reads_android_15_entries() {
        let isub = "defaultSmsSubId=1\n\nActive subscriptions:\n  [SubscriptionInfoInternal: id=1 iccId=8986 simSlotIndex=0 portIndex=0 carrierId=1 displayName=T-Mobile carrierName=T-Mobile mcc=310 mnc=260 countryIso=us]\n\nAll subscriptions:\n  [SubscriptionInfoInternal: id=9 simSlotIndex=-1]\n";
        let sims = parse_sims(isub, "", "").unwrap();
        assert_eq!(sims.len(), 1);
        assert_eq!(
            (sims[0].sub_id, sims[0].slot, sims[0].default_sms),
            (1, 0, true)
        );
        assert_eq!(sims[0].country, "us");
    }

    #[test]
    fn reads_android_9_entries() {
        let isub = " ActiveSubInfoList:\n  {id=1, iccId=8901 simSlotIndex=0 displayName=T-Mobile carrierName=Android nameSource=0 iconTint=-16746133 dataRoaming=0 iconBitmap=android.graphics.Bitmap@726164e mcc 310 mnc 260 isEmbedded false accessRules null cardId=8901}\n";
        let sims = parse_sims(isub, "", "").unwrap();
        assert_eq!((sims[0].sub_id, sims[0].slot), (1, 0));
        assert_eq!(sims[0].carrier, "Android");
    }

    #[test]
    fn keeps_spaces_in_values() {
        let f = fields("id=1 displayName=Vodafone UK carrierName=x");
        assert_eq!(f[1], ("displayName", "Vodafone UK".to_owned()));
    }
}
