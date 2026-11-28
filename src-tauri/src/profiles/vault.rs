use super::proto::email_key;
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;

const AGY_SERVICE: &str = "gemini";
const AGY_USER: &str = "antigravity";
const AGY_LABEL: &str = "Password for 'antigravity' on 'gemini'";

const TOOLKIT_SERVICE: &str = "app.agy-toolkit.desktop";
const VAULT_KEY_USER: &str = "vault-master-key";
const VAULT_KEY_LABEL: &str = "AGY Toolkit Profile Vault Master Key";

const VAULT_FILE: &str = "profiles-vault.enc";
const VAULT_LOCK: &str = "profiles-vault.lock";
const VAULT_MAGIC: &[u8; 5] = b"AGYV1";
const VAULT_AAD: &[u8] = b"app.agy-toolkit.desktop/profiles-vault/v1";
const MAX_VAULT_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct SavedBundle {
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyring_token: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub db_keys: HashMap<String, String>,
}

#[derive(Clone, Debug)]
pub enum VaultError {
    Locked(String),
    Unavailable(String),
    Io(String),
}

impl VaultError {
    pub fn into_message(self) -> String {
        match self {
            Self::Locked(msg) | Self::Unavailable(msg) | Self::Io(msg) => msg,
        }
    }
}

pub fn read_active_antigravity() -> Result<Option<String>, VaultError> {
    platform::read_secret(AGY_SERVICE, AGY_USER)
}

pub fn write_active_antigravity(raw_json: &str) -> Result<(), VaultError> {
    platform::write_secret(AGY_SERVICE, AGY_USER, AGY_LABEL, raw_json.as_bytes())
}

fn decode_master_key(encoded: &str) -> Option<[u8; 32]> {
    let raw = STANDARD.decode(encoded.trim()).ok()?;
    raw.try_into().ok()
}

fn get_or_create_master_key(create_if_missing: bool) -> Result<Option<[u8; 32]>, VaultError> {
    if let Some(existing) = platform::read_secret(TOOLKIT_SERVICE, VAULT_KEY_USER)? {
        if let Some(key) = decode_master_key(&existing) {
            return Ok(Some(key));
        }
        return Err(VaultError::Io(
            "Stored vault master key in OS keyring has an invalid format.".into(),
        ));
    }
    if !create_if_missing {
        return Ok(None);
    }

    let rng = SystemRandom::new();
    let mut key = [0u8; 32];
    rng.fill(&mut key)
        .map_err(|_| VaultError::Io("OS cryptographic RNG failed.".into()))?;
    let encoded = STANDARD.encode(key);
    platform::write_secret(
        TOOLKIT_SERVICE,
        VAULT_KEY_USER,
        VAULT_KEY_LABEL,
        encoded.as_bytes(),
    )?;
    Ok(Some(key))
}

pub fn seal_vault_bytes(key_bytes: &[u8; 32], plaintext: &[u8]) -> Result<Vec<u8>, VaultError> {
    let rng = SystemRandom::new();
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rng.fill(&mut nonce_bytes)
        .map_err(|_| VaultError::Io("OS cryptographic RNG failed.".into()))?;

    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| VaultError::Io("Failed to initialize AES-256-GCM key.".into()))?;
    let key = LessSafeKey::new(unbound);

    let mut in_out = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(VAULT_AAD),
        &mut in_out,
    )
    .map_err(|_| VaultError::Io("Failed to encrypt profile vault.".into()))?;

    let mut out = Vec::with_capacity(VAULT_MAGIC.len() + NONCE_LEN + in_out.len());
    out.extend_from_slice(VAULT_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&in_out);
    Ok(out)
}

pub fn open_vault_bytes(key_bytes: &[u8; 32], blob: &[u8]) -> Result<Vec<u8>, VaultError> {
    let header_len = VAULT_MAGIC.len() + NONCE_LEN;
    if blob.len() < header_len + 16 || &blob[..VAULT_MAGIC.len()] != VAULT_MAGIC {
        return Err(VaultError::Io("Saved profiles file is corrupted.".into()));
    }
    let nonce_bytes: [u8; NONCE_LEN] = blob[VAULT_MAGIC.len()..header_len]
        .try_into()
        .map_err(|_| VaultError::Io("Saved profiles file is corrupted.".into()))?;

    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| VaultError::Io("Failed to initialize encryption key.".into()))?;
    let key = LessSafeKey::new(unbound);

    let mut buf = blob[header_len..].to_vec();
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(VAULT_AAD),
            &mut buf,
        )
        .map_err(|_| VaultError::Io("Could not unlock saved profiles.".into()))?;
    Ok(plaintext.to_vec())
}

fn lock_vault(data_dir: &Path) -> Result<File, VaultError> {
    fs::create_dir_all(data_dir)
        .map_err(|err| VaultError::Io(format!("Could not create app data folder: {err}")))?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data_dir.join(VAULT_LOCK))
        .map_err(|err| VaultError::Io(format!("Could not open profile vault lock: {err}")))?;
    lock.lock()
        .map_err(|err| VaultError::Io(format!("Could not lock profile vault: {err}")))?;
    Ok(lock)
}

fn load_vault_map(
    data_dir: &Path,
    create_key_if_needed: bool,
) -> Result<BTreeMap<String, SavedBundle>, VaultError> {
    let vault_path = data_dir.join(VAULT_FILE);
    let meta = match fs::metadata(&vault_path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(VaultError::Io(format!("Could not inspect vault: {err}"))),
    };
    if meta.len() > MAX_VAULT_BYTES {
        return Err(VaultError::Io("Profile vault exceeds size limit.".into()));
    }
    let Some(key) = get_or_create_master_key(create_key_if_needed)? else {
        return Err(VaultError::Unavailable(
            "Vault master key is missing from OS keyring.".into(),
        ));
    };
    let encrypted = fs::read(&vault_path)
        .map_err(|err| VaultError::Io(format!("Could not read profile vault: {err}")))?;
    let plaintext = open_vault_bytes(&key, &encrypted)?;
    serde_json::from_slice(&plaintext)
        .map_err(|err| VaultError::Io(format!("Corrupted profile vault contents: {err}")))
}

fn save_vault_map(
    data_dir: &Path,
    map: &BTreeMap<String, SavedBundle>,
) -> Result<(), VaultError> {
    if map.is_empty() {
        let vault_path = data_dir.join(VAULT_FILE);
        if vault_path.exists() {
            fs::remove_file(&vault_path)
                .map_err(|err| VaultError::Io(format!("Could not clear empty vault: {err}")))?;
        }
        return Ok(());
    }
    let key = get_or_create_master_key(true)?.ok_or_else(|| {
        VaultError::Unavailable("Could not initialize vault master key in OS keyring.".into())
    })?;
    let json_bytes = serde_json::to_vec(map)
        .map_err(|err| VaultError::Io(format!("Could not serialize profile vault: {err}")))?;
    let encrypted = seal_vault_bytes(&key, &json_bytes)?;

    let mut tmp = tempfile::NamedTempFile::new_in(data_dir)
        .map_err(|err| VaultError::Io(format!("Could not stage profile vault: {err}")))?;
    tmp.write_all(&encrypted)
        .and_then(|_| tmp.flush())
        .map_err(|err| VaultError::Io(format!("Could not write profile vault: {err}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600));
    }
    tmp.persist(data_dir.join(VAULT_FILE))
        .map_err(|err| VaultError::Io(format!("Could not save profile vault: {}", err.error)))?;
    Ok(())
}

pub fn vault_mtime(data_dir: &Path) -> Option<std::time::SystemTime> {
    data_dir
        .join(VAULT_FILE)
        .metadata()
        .ok()
        .and_then(|m| m.modified().ok())
}

pub fn write_saved_bundle(data_dir: &Path, bundle: &SavedBundle) -> Result<(), VaultError> {
    let email = email_key(&bundle.email)
        .ok_or_else(|| VaultError::Io("Invalid account email".into()))?;
    let _lock = lock_vault(data_dir)?;
    let mut map = match load_vault_map(data_dir, true) {
        Ok(existing) => existing,
        Err(VaultError::Unavailable(_)) => BTreeMap::new(),
        Err(other) => return Err(other),
    };
    let mut normalized = bundle.clone();
    normalized.email = email.clone();
    map.insert(email, normalized);
    save_vault_map(data_dir, &map)
}

pub fn read_saved_bundle(data_dir: &Path, email: &str) -> Result<Option<SavedBundle>, VaultError> {
    let normalized = email_key(email)
        .ok_or_else(|| VaultError::Io("Invalid account email".into()))?;
    let map = load_vault_map(data_dir, false)?;
    Ok(map.get(&normalized).cloned())
}

pub fn delete_saved_bundle(data_dir: &Path, email: &str) -> Result<bool, VaultError> {
    let normalized = email_key(email)
        .ok_or_else(|| VaultError::Io("Invalid account email".into()))?;
    let _lock = lock_vault(data_dir)?;
    let mut map = load_vault_map(data_dir, false)?;
    let existed = map.remove(&normalized).is_some();
    if existed {
        save_vault_map(data_dir, &map)?;
    }
    Ok(existed)
}

pub fn list_saved_bundles(data_dir: &Path) -> Result<Vec<SavedBundle>, VaultError> {
    let map = load_vault_map(data_dir, false)?;
    let mut out = Vec::with_capacity(map.len());
    for (email, mut bundle) in map {
        if let Some(clean_email) = email_key(&email) {
            bundle.email = clean_email;
            if bundle.keyring_token.is_some() || !bundle.db_keys.is_empty() {
                out.push(bundle);
            }
        }
    }
    Ok(out)
}

#[cfg(target_os = "linux")]
mod platform {
    use super::VaultError;
    use dbus::arg::{PropMap, RefArg, Variant};
    use dbus::blocking::Connection;
    use dbus::Path;
    use std::collections::HashMap;
    use std::time::Duration;

    const DEST: &str = "org.freedesktop.secrets";
    const SERVICE_PATH: &str = "/org/freedesktop/secrets";
    const DEFAULT_COLLECTION: &str = "/org/freedesktop/secrets/aliases/default";
    const TIMEOUT: Duration = Duration::from_secs(4);

    struct SecretSession<'a> {
        conn: &'a Connection,
        path: Path<'static>,
    }

    impl Drop for SecretSession<'_> {
        fn drop(&mut self) {
            let proxy = self.conn.with_proxy(DEST, &self.path, TIMEOUT);
            let _: Result<(), _> = proxy.method_call("org.freedesktop.Secret.Session", "Close", ());
        }
    }

    fn connect() -> Result<Connection, VaultError> {
        Connection::new_session().map_err(|err| {
            VaultError::Unavailable(format!(
                "System keyring D-Bus session is unavailable: {err}"
            ))
        })
    }

    fn map_dbus_error(err: dbus::Error) -> VaultError {
        let name = err.name().unwrap_or_default();
        let msg = err.message().unwrap_or("D-Bus error");
        if name.contains("ServiceUnknown")
            || name.contains("NameHasNoOwner")
            || name.contains("ServiceNotFound")
        {
            VaultError::Unavailable(
                "System keyring service (org.freedesktop.secrets) is not running. Start GNOME Keyring or KWallet to access saved profiles.".into(),
            )
        } else if name.contains("NoSuchObject") {
            VaultError::Unavailable(
                "No default keyring collection exists yet. Create or unlock a default keyring (GNOME Keyring / KWallet) and try again.".into(),
            )
        } else if name.contains("IsLocked") {
            VaultError::Locked("System keyring is locked. Unlock your desktop keyring and try again.".into())
        } else {
            VaultError::Io(format!("System keyring error ({name}): {msg}"))
        }
    }

    fn open_session(conn: &Connection) -> Result<SecretSession<'_>, VaultError> {
        let proxy = conn.with_proxy(DEST, SERVICE_PATH, TIMEOUT);
        let empty = Variant(Box::new(String::new()) as Box<dyn RefArg>);
        let (_, session_path): (Variant<Box<dyn RefArg>>, Path<'static>) = proxy
            .method_call("org.freedesktop.Secret.Service", "OpenSession", ("plain", empty))
            .map_err(map_dbus_error)?;
        Ok(SecretSession {
            conn,
            path: session_path,
        })
    }

    fn try_unlock(conn: &Connection, objects: Vec<Path<'static>>) -> Result<(), VaultError> {
        if objects.is_empty() {
            return Ok(());
        }
        let proxy = conn.with_proxy(DEST, SERVICE_PATH, TIMEOUT);
        let (unlocked, prompt): (Vec<Path<'static>>, Path<'static>) = proxy
            .method_call("org.freedesktop.Secret.Service", "Unlock", (objects,))
            .map_err(map_dbus_error)?;
        if unlocked.is_empty() && &*prompt != "/" {
            return Err(VaultError::Locked(
                "System keyring is locked. Unlock it and try again.".into(),
            ));
        }
        Ok(())
    }

    fn ensure_collection_unlocked(conn: &Connection) -> Result<(), VaultError> {
        let proxy = conn.with_proxy(DEST, DEFAULT_COLLECTION, TIMEOUT);
        use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
        let locked: bool = proxy
            .get("org.freedesktop.Secret.Collection", "Locked")
            .map_err(map_dbus_error)?;
        if locked {
            try_unlock(conn, vec![Path::from(DEFAULT_COLLECTION).into_static()])?;
            let still_locked: bool = proxy
                .get("org.freedesktop.Secret.Collection", "Locked")
                .map_err(map_dbus_error)?;
            if still_locked {
                return Err(VaultError::Locked(
                    "System keyring is locked. Unlock it and try again.".into(),
                ));
            }
        }
        Ok(())
    }

    type SecretTuple = (Path<'static>, Vec<u8>, Vec<u8>, String);

    pub fn read_secret(service: &str, username: &str) -> Result<Option<String>, VaultError> {
        let conn = connect()?;
        let proxy = conn.with_proxy(DEST, SERVICE_PATH, TIMEOUT);
        let mut attrs = HashMap::new();
        attrs.insert("service", service);
        attrs.insert("username", username);

        let (mut unlocked, locked): (Vec<Path<'static>>, Vec<Path<'static>>) = proxy
            .method_call("org.freedesktop.Secret.Service", "SearchItems", (attrs,))
            .map_err(map_dbus_error)?;

        if unlocked.is_empty() && !locked.is_empty() {
            try_unlock(&conn, locked.clone())?;
            unlocked = locked;
        }
        let Some(first) = unlocked.into_iter().next() else {
            return Ok(None);
        };

        let session = open_session(&conn)?;
        let (secrets,): (HashMap<Path<'static>, SecretTuple>,) = proxy
            .method_call(
                "org.freedesktop.Secret.Service",
                "GetSecrets",
                (vec![first], session.path.clone()),
            )
            .map_err(map_dbus_error)?;

        let Some((_, _, value, _)) = secrets.into_values().next() else {
            return Ok(None);
        };
        String::from_utf8(value)
            .map(Some)
            .map_err(|_| VaultError::Io("Keyring secret is not valid UTF-8".into()))
    }

    pub fn write_secret(
        service: &str,
        username: &str,
        label: &str,
        payload: &[u8],
    ) -> Result<(), VaultError> {
        let conn = connect()?;
        ensure_collection_unlocked(&conn)?;
        let session = open_session(&conn)?;

        let mut attrs: HashMap<String, String> = HashMap::new();
        attrs.insert("service".into(), service.into());
        attrs.insert("username".into(), username.into());

        let mut props: PropMap = HashMap::new();
        props.insert(
            "org.freedesktop.Secret.Item.Label".into(),
            Variant(Box::new(label.to_owned()) as Box<dyn RefArg>),
        );
        props.insert(
            "org.freedesktop.Secret.Item.Attributes".into(),
            Variant(Box::new(attrs) as Box<dyn RefArg>),
        );

        let secret: SecretTuple = (
            session.path.clone(),
            Vec::new(),
            payload.to_vec(),
            "text/plain; charset=utf8".into(),
        );

        let collection = conn.with_proxy(DEST, DEFAULT_COLLECTION, TIMEOUT);
        let (item_path, prompt): (Path<'static>, Path<'static>) = collection
            .method_call(
                "org.freedesktop.Secret.Collection",
                "CreateItem",
                (props, secret, true),
            )
            .map_err(map_dbus_error)?;

        if &*item_path == "/" && &*prompt != "/" {
            return Err(VaultError::Locked(
                "System keyring is locked. Unlock it and try again.".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(windows)]
mod platform {
    use super::VaultError;
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_NO_SUCH_LOGON_SESSION, ERROR_NOT_FOUND, GetLastError,
    };
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW, CredWriteW,
    };

    fn wide_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn target_name(service: &str, username: &str) -> String {
        format!("{service}:{username}")
    }

    pub fn read_secret(service: &str, username: &str) -> Result<Option<String>, VaultError> {
        let target = wide_null(&target_name(service, username));
        let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: target is null-terminated UTF-16 and cred_ptr is freed via CredFree on success.
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            if code == ERROR_NOT_FOUND {
                return Ok(None);
            }
            if code == ERROR_NO_SUCH_LOGON_SESSION {
                return Err(VaultError::Locked(
                    "Windows logon credential session is locked or unavailable.".into(),
                ));
            }
            return Err(VaultError::Io(format!(
                "Windows Credential Manager read failed (code {code})"
            )));
        }
        let result = unsafe {
            let cred = &*cred_ptr;
            let bytes = if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
            };
            String::from_utf8(bytes.to_vec())
                .map(Some)
                .map_err(|_| VaultError::Io("Credential payload is not valid UTF-8".into()))
        };
        unsafe { CredFree(cred_ptr.cast()) };
        result
    }

    pub fn write_secret(
        service: &str,
        username: &str,
        label: &str,
        payload: &[u8],
    ) -> Result<(), VaultError> {
        let mut target = wide_null(&target_name(service, username));
        let mut user = wide_null(username);
        let mut comment = wide_null(label);
        let mut blob = payload.to_vec();

        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            Comment: comment.as_mut_ptr(),
            LastWritten: unsafe { std::mem::zeroed() },
            CredentialBlobSize: u32::try_from(blob.len())
                .map_err(|_| VaultError::Io("Credential payload exceeds Win32 limit".into()))?,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: std::ptr::null_mut(),
            UserName: user.as_mut_ptr(),
        };

        // SAFETY: All pointers in CREDENTIALW outlive CredWriteW.
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            if code == ERROR_NO_SUCH_LOGON_SESSION {
                return Err(VaultError::Locked(
                    "Windows credential session is locked or unavailable. Sign in interactively and try again.".into(),
                ));
            }
            if code == ERROR_ACCESS_DENIED {
                return Err(VaultError::Io(
                    "Access denied by Windows Credential Manager.".into(),
                ));
            }
            return Err(VaultError::Io(format!(
                "Windows Credential Manager write failed (code {code})"
            )));
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    use super::VaultError;

    pub fn read_secret(_service: &str, _username: &str) -> Result<Option<String>, VaultError> {
        Ok(None)
    }

    pub fn write_secret(
        _service: &str,
        _username: &str,
        _label: &str,
        _payload: &[u8],
    ) -> Result<(), VaultError> {
        Err(VaultError::Unavailable(
            "OS keyring is not supported on this platform".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_256_gcm_vault_encrypts_large_bundles_and_rejects_tampering() {
        let key = [0x42u8; 32];
        let mut bundle = SavedBundle {
            email: "user@example.test".into(),
            keyring_token: Some("{\"id_token_email\":\"user@example.test\"}".into()),
            db_keys: HashMap::new(),
        };
        bundle
            .db_keys
            .insert("antigravityUnifiedStateSync.userStatus".into(), "A".repeat(24_000));
        let map = BTreeMap::from([(String::from("user@example.test"), bundle)]);
        let plaintext = serde_json::to_vec(&map).unwrap();

        let sealed1 = seal_vault_bytes(&key, &plaintext).unwrap();
        let sealed2 = seal_vault_bytes(&key, &plaintext).unwrap();
        assert_ne!(sealed1, sealed2, "Random nonces must produce distinct ciphertexts");
        assert!(!String::from_utf8_lossy(&sealed1).contains("user@example.test"));

        let opened = open_vault_bytes(&key, &sealed1).unwrap();
        assert_eq!(opened, plaintext);

        let mut tampered = sealed1.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(open_vault_bytes(&key, &tampered).is_err());

        let wrong_key = [0x99u8; 32];
        assert!(open_vault_bytes(&wrong_key, &sealed1).is_err());
    }
}
