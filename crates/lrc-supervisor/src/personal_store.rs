//! Public preferences and directory cache live in the profile. The desktop credential
//! store holds the device bearer token. Each credential is bound to its directory and device.
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

pub(crate) fn write_atomic(path: &Path, data: &str) -> Result<(), String> {
    let temp = path.with_extension("new");
    let mut file = fs::File::create(&temp).map_err(|e| e.to_string())?;
    file.write_all(data.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    drop(file);
    fs::rename(temp, path).map_err(|e| e.to_string())
}

#[derive(Clone)]
pub(crate) struct Preferences {
    path: PathBuf,
    pub device_id: String,
    pub allow: bool,
    pub ssh_enabled: bool,
    pub restore_login: bool,
}

impl Preferences {
    pub fn open(dir: &Path, ssh_configured: bool) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let path = dir.join("personal-device.txt");
        match fs::read_to_string(&path) {
            Ok(text) => {
                let mut lines = text.lines();
                let device_id = lines.next().unwrap_or("");
                if device_id.len() != 32 || !device_id.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("本机设备标识损坏".into());
                }
                let mut switch = || {
                    lines
                        .next()
                        .and_then(|v| v.parse::<bool>().ok())
                        .ok_or_else(|| String::from("本机被控设置损坏"))
                };
                Ok(Self {
                    path,
                    device_id: device_id.to_string(),
                    allow: switch()?,
                    ssh_enabled: switch()?,
                    restore_login: switch()?,
                })
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let prefs = Self {
                    path,
                    device_id: new_id()?,
                    allow: true,
                    ssh_enabled: ssh_configured,
                    restore_login: false,
                };
                prefs.save()?;
                Ok(prefs)
            }
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        write_atomic(
            &self.path,
            &format!(
                "{}\n{}\n{}\n{}\n",
                self.device_id, self.allow, self.ssh_enabled, self.restore_login
            ),
        )
    }
}

#[cfg(windows)]
fn new_id() -> Result<String, String> {
    let id = unsafe { windows::Win32::System::Com::CoCreateGuid() }.map_err(|e| e.to_string())?;
    Ok(format!("{:032x}", id.to_u128()))
}

#[cfg(not(windows))]
fn new_id() -> Result<String, String> {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| e.to_string())?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

pub(crate) struct Credential {
    pub account: String,
    pub room: u32,
    pub token: String,
}

impl Credential {
    fn encode(&self) -> String {
        format!("{}\n{}\n{}", self.room, self.token, self.account)
    }

    fn decode(data: &str) -> Result<Self, String> {
        let mut lines = data.splitn(3, '\n');
        let room = lines
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or("保存的设备房间损坏")?;
        let token = lines
            .next()
            .filter(|s| !s.is_empty())
            .ok_or("保存的登录凭据损坏")?
            .to_owned();
        let account = lines
            .next()
            .filter(|s| !s.is_empty())
            .ok_or("保存的账号损坏")?
            .to_owned();
        Ok(Self {
            room,
            token,
            account,
        })
    }
}

#[cfg(windows)]
pub(crate) mod vault {
    use super::Credential;
    use windows::core::{HRESULT, HSTRING, PWSTR};
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::*;

    pub fn read(key: &str) -> Result<Option<Credential>, String> {
        let mut record = std::ptr::null_mut();
        let target = HSTRING::from(key);
        match unsafe { CredReadW(&target, CRED_TYPE_GENERIC, None, &mut record) } {
            Ok(()) => {}
            Err(e) if e.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => return Ok(None),
            Err(e) => return Err(format!("读取 Windows 凭据失败：{e}")),
        }
        let raw = unsafe {
            let data = if (*record).CredentialBlobSize > 0 && !(*record).CredentialBlob.is_null() {
                std::slice::from_raw_parts(
                    (*record).CredentialBlob,
                    (*record).CredentialBlobSize as usize,
                )
                .to_vec()
            } else {
                Vec::new()
            };
            CredFree(record.cast());
            data
        };
        let data = std::str::from_utf8(&raw).map_err(|_| "保存的登录凭据损坏")?;
        Credential::decode(data).map(Some)
    }

    pub fn write(key: &str, login: &Credential) -> Result<(), String> {
        let target = HSTRING::from(key);
        let mut bytes = login.encode().into_bytes();
        let record = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_ptr() as *mut u16),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            CredentialBlob: bytes.as_mut_ptr(),
            CredentialBlobSize: bytes.len() as u32,
            ..Default::default()
        };
        unsafe { CredWriteW(&record, 0) }.map_err(|e| format!("保存 Windows 凭据失败：{e}"))
    }

    pub fn delete(key: &str) -> Result<(), String> {
        match unsafe { CredDeleteW(&HSTRING::from(key), CRED_TYPE_GENERIC, None) } {
            Ok(()) => Ok(()),
            Err(e) if e.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => Ok(()),
            Err(e) => Err(format!("删除 Windows 凭据失败：{e}")),
        }
    }
}

#[cfg(target_os = "linux")]
#[path = "secret_service.rs"]
pub(crate) mod vault;

#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) mod vault {
    use super::Credential;
    pub fn read(_: &str) -> Result<Option<Credential>, String> {
        Ok(None)
    }
    pub fn write(_: &str, _: &Credential) -> Result<(), String> {
        Err("保存个人账号需要 Windows 凭据管理器".into())
    }
    pub fn delete(_: &str) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    #[ignore = "requires an unlocked desktop credential store"]
    fn isolated_credential_roundtrip() {
        struct Entry(String);
        impl Drop for Entry {
            fn drop(&mut self) {
                let _ = vault::delete(&self.0);
            }
        }
        let key = format!("LRC/test/{}", new_id().unwrap());
        assert!(vault::read(&key).unwrap().is_none());
        let entry = Entry(key);
        let temporary = Credential {
            account: "临时测试".into(),
            room: 314,
            token: "temporary-test-token".into(),
        };
        vault::write(&entry.0, &temporary).unwrap();
        let loaded = vault::read(&entry.0).unwrap().unwrap();
        assert_eq!(
            (loaded.account, loaded.room, loaded.token),
            (temporary.account, temporary.room, temporary.token)
        );
        vault::delete(&entry.0).unwrap();
        assert!(vault::read(&entry.0).unwrap().is_none());
    }

    #[test]
    fn identity_and_independent_switches_survive_reopen() {
        let dir = std::env::temp_dir().join(format!("lrc-prefs-{}", new_id().unwrap()));
        let mut prefs = Preferences::open(&dir, true).unwrap();
        let id = prefs.device_id.clone();
        assert!(!prefs.restore_login);
        prefs.restore_login = true;
        prefs.ssh_enabled = false;
        prefs.allow = false;
        prefs.save().unwrap();
        let mut resumed = Preferences::open(&dir, true).unwrap();
        assert_eq!(resumed.device_id, id);
        assert!(!resumed.allow && !resumed.ssh_enabled);
        assert!(resumed.restore_login);
        resumed.allow = true;
        resumed.restore_login = false;
        resumed.save().unwrap();
        let signed_out = Preferences::open(&dir, true).unwrap();
        assert!(!signed_out.ssh_enabled && !signed_out.restore_login);
        fs::remove_file(resumed.path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
