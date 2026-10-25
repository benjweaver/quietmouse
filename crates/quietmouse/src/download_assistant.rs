//! Opt-in, machine-wide protection against the software component Windows Update
//! uses to install Logitech Download Assistant. The background agent never calls this.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use windows_registry::{Key, LOCAL_MACHINE};

// From Logitech's software-component INF, not a mouse/keyboard HID ID. Do not
// block HID IDs or the SoftwareComponent class: those include functional devices.
// Policy schema: Windows/PolicyDefinitions/DeviceInstallation.admx, IDs_Deny.
// https://learn.microsoft.com/windows/client-management/mdm/policy-csp-deviceinstallation
const HARDWARE_ID: &str = r"SWC\VID_046D&PID_0001";
const RESTRICTIONS: &str = r"SOFTWARE\Policies\Microsoft\Windows\DeviceInstall\Restrictions";
const DENY: &str = "DenyDeviceIDs";
const RUN: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Action {
    Status,
    /// Requires an administrator terminal; also removes the installed assistant.
    Block,
    /// Requires an administrator terminal; allows future installs without reinstalling.
    Unblock,
}

/// Missing registry keys/values are normal; denied access and malformed data aren't.
fn optional<T>(result: windows_registry::Result<T>) -> anyhow::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if matches!(error.code().0 as u32, 0x80070002 | 0x80070003) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn entries(key: &Key) -> anyhow::Result<Vec<(String, String)>> {
    let Some(list) = optional(key.open(DENY))? else {
        return Ok(Vec::new());
    };
    list.values()?
        .map(|(name, value)| Ok((name, String::try_from(value)?)))
        .collect()
}

fn matches_id(value: &str) -> bool {
    value.eq_ignore_ascii_case(HARDWARE_ID)
}

/// Keep existing rules and reuse an existing match, including differently cased IDs.
fn addition(enabled: bool, values: &[(String, String)]) -> anyhow::Result<Option<String>> {
    ensure!(
        enabled || values.iter().all(|(_, value)| matches_id(value)),
        "the device deny list is disabled and contains other rules; enabling it would also block those devices"
    );
    if values.iter().any(|(_, value)| matches_id(value)) {
        return Ok(None);
    }
    Ok((1_u32..)
        .map(|index| index.to_string())
        .find(|name| values.iter().all(|(existing, _)| existing != name)))
}

pub fn run(action: Action) -> anyhow::Result<()> {
    if matches!(action, Action::Status) {
        let key = optional(LOCAL_MACHINE.open(RESTRICTIONS))?;
        let blocked = match key {
            Some(key) => {
                optional(key.get_u32(DENY))? == Some(1) && entries(&key)?.iter().any(|(_, value)| matches_id(value))
            }
            None => false,
        };
        println!(
            "Logitech Download Assistant installation: {}",
            if blocked {
                "blocked by device ID policy"
            } else {
                "not blocked by device ID policy"
            }
        );
        println!(
            "Installed assistant: {}",
            if assistant_dir()?.join(r"bin\logi_download_assistant.exe").exists() {
                "present"
            } else {
                "absent"
            }
        );
        let packages = assistant_packages(&windows_dir()?)?;
        println!(
            "Dedicated assistant driver packages: {}",
            if packages.is_empty() {
                "none".to_owned()
            } else {
                packages.join(", ")
            }
        );
        println!("This checks the local policy. Organization policies can override it.");
        return Ok(());
    }

    // Opening for write fails before changing anything in a normal terminal. No
    // auto-elevation, scheduled task, or privileged background service is needed.
    let key = LOCAL_MACHINE
        .create(RESTRICTIONS)
        .context("this one-time change needs an administrator terminal; quietmouse itself runs without admin rights")?;
    let values = entries(&key)?;
    match action {
        Action::Block => {
            let name = addition(optional(key.get_u32(DENY))? == Some(1), &values)?;
            if let Some(name) = name {
                key.create(DENY)?.set_string(name, HARDWARE_ID)?;
            }
            key.set_u32(DENY, 1)?;
            println!("Blocked the Download Assistant software-component ID: {HARDWARE_ID}");
            cleanup().context(
                "the installation block is set, but cleanup failed; rerun `quietmouse download-assistant block`",
            )?;
        }
        Action::Unblock => {
            if let Some(list) = optional(key.open(DENY))? {
                let list = list.options().read().write().open("")?;
                for (name, value) in values {
                    if matches_id(&value) {
                        list.remove_value(name)?;
                    }
                }
            }
            // Leave the enable switch and every unrelated policy unchanged.
            println!("Removed the Download Assistant device ID from the deny list. Nothing was reinstalled.");
        }
        Action::Status => unreachable!(),
    }
    Ok(())
}

fn assistant_dir() -> anyhow::Result<PathBuf> {
    let program_files = std::env::var_os("ProgramW6432")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .context("Windows has no Program Files directory")?;
    Ok(PathBuf::from(program_files).join("LogiDownloadAssistant"))
}

/// Accept only the assistant's dedicated software-component package. Legacy LDA
/// HID packages and extension packages also mention it, but must stay installed.
fn assistant_package(inf: &str) -> bool {
    let lines: Vec<_> = inf
        .lines()
        .map(|line| line.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
        .collect();
    let field = |name: &str, value: &str| {
        lines.iter().any(|line| {
            line.split_once('=')
                .is_some_and(|(key, data)| key.trim() == name && data.trim() == value)
        })
    };
    field("class", "softwarecomponent")
        && field("classguid", "{5c4c3332-344d-483c-8739-259e934c9cc8}")
        && lines
            .iter()
            .any(|line| line.starts_with("softwarebinary") && line.contains("logi_download_assistant-"))
        && lines.iter().any(|line| {
            line.split_once(',')
                .is_some_and(|(_, id)| id.trim().eq_ignore_ascii_case(HARDWARE_ID))
        })
}

fn windows_dir() -> anyhow::Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("SystemRoot").context("Windows has no SystemRoot")?,
    ))
}

fn assistant_packages(windows: &std::path::Path) -> anyhow::Result<Vec<String>> {
    let mut packages = Vec::new();
    // Discover published names at runtime: oem numbers differ on every PC.
    for entry in fs::read_dir(windows.join("INF"))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.starts_with("oem") || !name.ends_with(".inf") {
            continue;
        }
        let bytes = fs::read(entry.path())?;
        // Driver INFs can be ANSI/UTF-8 or UTF-16LE.
        let text = if bytes.starts_with(&[0xff, 0xfe]) {
            String::from_utf16_lossy(
                &bytes[2..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect::<Vec<_>>(),
            )
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        if assistant_package(&text) {
            packages.push(name);
        }
    }
    packages.sort();
    Ok(packages)
}

fn cleanup() -> anyhow::Result<()> {
    let windows = windows_dir()?;
    let mut reboot = false;
    // Remove the component's device nodes too, so future enumeration is a new
    // install subject to the deny rule. Don't enable DenyDeviceIDsRetroactive:
    // that would disable existing devices covered by unrelated deny rules.
    if let Some(devices) = optional(LOCAL_MACHINE.open(r"SYSTEM\CurrentControlSet\Enum\SWD\DRIVERENUM"))? {
        let mut instances = Vec::new();
        for name in devices.keys()? {
            let key = devices.open(&name)?;
            if optional(key.get_multi_string("HardwareID"))?.is_some_and(|ids| ids.iter().any(|id| matches_id(id))) {
                instances.push(format!(r"SWD\DRIVERENUM\{name}"));
            }
        }
        for instance in instances {
            let status = Command::new(windows.join(r"System32\pnputil.exe"))
                .args(["/remove-device", &instance])
                .status()
                .context("can't run pnputil")?;
            ensure!(
                status.success() || status.code() == Some(3010),
                "couldn't remove assistant component {instance}: {status}"
            );
            reboot |= status.code() == Some(3010);
        }
    }
    for name in assistant_packages(&windows)? {
        let status = Command::new(windows.join(r"System32\pnputil.exe"))
            .args(["/delete-driver", &name, "/uninstall"])
            .status()
            .context("can't run pnputil")?;
        ensure!(
            status.success() || status.code() == Some(3010),
            "couldn't remove {name}: {status}"
        );
        reboot |= status.code() == Some(3010);
    }

    let dir = assistant_dir()?;
    let uninstaller = dir.join("Uninstall.exe");
    if uninstaller.exists() {
        let status = Command::new(&uninstaller)
            .arg("/S")
            .status()
            .context("can't start the Download Assistant uninstaller")?;
        ensure!(status.success(), "Download Assistant uninstaller failed: {status}");
        // NSIS can hand off to a temporary copy before its original process exits.
        let deadline = Instant::now() + Duration::from_secs(30);
        while dir.join(r"bin\logi_download_assistant.exe").exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(200));
        }
    }
    ensure!(
        !dir.join(r"bin\logi_download_assistant.exe").exists(),
        "Download Assistant is still installed at {}; remove it in Settings > Apps, then rerun this command",
        dir.display()
    );

    for root in [&LOCAL_MACHINE, &windows_registry::CURRENT_USER] {
        for path in [RUN.to_owned(), RUN.replacen("SOFTWARE\\", "SOFTWARE\\WOW6432Node\\", 1)] {
            if let Some(key) = optional(root.open(path))? {
                for (name, binary) in [
                    ("Logitech Download Assistant", "logilda.dll"),
                    ("Logi Download Assistant", "logi_download_assistant.exe"),
                ] {
                    if optional(key.get_string(name))?.is_some_and(|value| value.to_ascii_lowercase().contains(binary))
                    {
                        key.options().read().write().open("")?.remove_value(name)?;
                    }
                }
            }
        }
    }
    if reboot {
        println!("Restart Windows to finish removing the assistant's software component.");
    }
    println!("Download Assistant removed and startup entries cleared. Mouse and keyboard drivers were kept.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_unrelated_rules_and_reuses_existing_matches() {
        let other = vec![
            ("1".to_owned(), r"USB\OTHER".to_owned()),
            ("3".to_owned(), r"SWC\OTHER".to_owned()),
        ];
        assert_eq!(addition(true, &other).unwrap().as_deref(), Some("2"));
        assert!(addition(false, &other).is_err());
        let existing = vec![("7".to_owned(), HARDWARE_ID.to_ascii_lowercase())];
        assert_eq!(addition(true, &existing).unwrap(), None);
        assert_eq!(addition(false, &existing).unwrap(), None);
        assert_eq!(addition(false, &[]).unwrap().as_deref(), Some("1"));
        assert!(!matches_id(r"HID\VID_046D&PID_0001"));
    }

    #[test]
    fn removes_only_the_dedicated_assistant_package() {
        let inf = "[Version]\nClass = SoftwareComponent\nClassGuid = {5c4c3332-344d-483c-8739-259e934c9cc8}\n[Models]\n%Name% = Install, SWC\\VID_046D&PID_0001\n[Software]\nSoftwareBinary = logi_download_assistant-2.0.1020-win64.exe\n";
        assert!(assistant_package(inf));
        assert!(assistant_package(&inf.to_uppercase()));
        assert!(!assistant_package(&inf.replace("SoftwareComponent", "HIDClass")));
        assert!(!assistant_package(&inf.replace("SoftwareComponent", "Extension")));
        assert!(!assistant_package(&inf.replace(HARDWARE_ID, r"SWC\OTHER")));
        assert!(!assistant_package(
            "; Class = SoftwareComponent\n; SWC\\VID_046D&PID_0001\n; logi_download_assistant-installer.exe"
        ));
    }

    #[test]
    fn discovers_packages_in_both_inf_encodings_without_touching_hid_drivers() {
        let root = std::env::temp_dir().join(format!(
            "quietmouse-inf-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir = root.join("INF");
        fs::create_dir_all(&dir).unwrap();
        let inf = "[Version]\r\nClass=SoftwareComponent\r\nClassGuid={5c4c3332-344d-483c-8739-259e934c9cc8}\r\n%Name%=Install,SWC\\VID_046D&PID_0001\r\nSoftwareBinary=logi_download_assistant-1.0.exe\r\n";
        let utf16: Vec<u8> = std::iter::once(0xfeff_u16)
            .chain(inf.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        fs::write(dir.join("oem12.inf"), inf).unwrap();
        fs::write(dir.join("oem45.inf"), utf16).unwrap();
        fs::write(dir.join("oem78.inf"), inf.replace("SoftwareComponent", "HIDClass")).unwrap();
        fs::write(dir.join("input.inf"), inf).unwrap();
        assert_eq!(assistant_packages(&root).unwrap(), ["oem12.inf", "oem45.inf"]);
        for name in ["oem12.inf", "oem45.inf", "oem78.inf", "input.inf"] {
            fs::remove_file(dir.join(name)).unwrap();
        }
        fs::remove_dir(dir).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
