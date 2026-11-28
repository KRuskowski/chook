//! Where `chook --login` keeps API keys.
//!
//! Keys go into the system's credential store when there is one: the
//! Windows Credential Manager, the macOS Keychain, or a Secret Service on
//! Linux (GNOME Keyring, KWallet, KeePassXC), under the service name
//! `chook` with the provider's name as the account. Otherwise they go into
//! a file of their own, `<config folder>/keys/<provider>`, readable only by
//! the user (folder 0700, file 0600 on Unix; on Windows the user profile's
//! permissions apply).
//!
//! On Linux, chook only uses a Secret Service that is already running. It
//! asks the session bus whether `org.freedesktop.secrets` has an owner
//! (`NameHasOwner`, which never starts anything) and leaves the keyring
//! alone otherwise: talking to the name directly would make the bus start
//! one through D-Bus activation, which can pop up a "create a new wallet"
//! dialog in the middle of someone's desktop. Without a session bus
//! address in the environment there is no check at all, so libdbus never
//! tries to launch a bus either.
//!
//! On Windows, a session that cannot reach the Credential Manager (an ssh
//! login with a key, a service) is treated the same way as a Linux session
//! without a Secret Service: see [`unreachable_store`].
//!
//! The `key_store` setting picks the place: `auto` (the default) as
//! described, `keyring` for the credential store only, `file` for files
//! only. Reading looks in the keyring first and then in the file, so a key
//! saved while no Secret Service was running is still found later.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

/// Service name of chook's entries in the credential store.
pub const SERVICE: &str = "chook";
/// The D-Bus name a running Secret Service owns.
pub const SECRETS_NAME: &str = "org.freedesktop.secrets";
/// Longest provider name that can hold a stored key.
pub const NAME_MAX: usize = 40;

/// The `key_store` setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
  /// The credential store if one is available, else a file.
  #[default]
  Auto,
  /// Only the credential store.
  Keyring,
  /// Only files.
  File,
}

/// Where a stored key is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
  Keyring,
  File(PathBuf),
}

impl Place {
  /// "keyring" or "file", for `--providers`.
  pub fn label(&self) -> &'static str {
    match self {
      Place::Keyring => "keyring",
      Place::File(_) => "file",
    }
  }

  /// Where the key is, e.g. "the system keyring (Secret Service)" or the
  /// path of the key file.
  pub fn location(&self) -> String {
    match self {
      Place::Keyring => format!("the system keyring ({})", keyring_name()),
      Place::File(path) => path.display().to_string(),
    }
  }
}

/// Name of this system's credential store, for messages.
pub fn keyring_name() -> &'static str {
  if cfg!(windows) {
    "Windows Credential Manager"
  } else if cfg!(target_os = "macos") {
    "macOS Keychain"
  } else {
    "Secret Service"
  }
}

/// Whether to use the credential store, given the setting, whether this
/// system's store is built in (Windows, macOS) and, on Linux, whether a
/// Secret Service is running. `running` is only called when the answer
/// depends on it. `Err` explains why `key_store = "keyring"` cannot work.
pub fn use_keyring(
  mode: Mode,
  native: bool,
  running: impl FnOnce() -> bool,
) -> Result<bool, String> {
  match mode {
    Mode::File => Ok(false),
    _ if native => Ok(true),
    Mode::Auto => Ok(running()),
    Mode::Keyring if running() => Ok(true),
    Mode::Keyring => Err(format!(
      "key_store = \"keyring\" is set, but no Secret Service is running on \
       the session bus ({SECRETS_NAME} has no owner). chook does not start \
       one; unlock or start your keyring (GNOME Keyring, KWallet, \
       KeePassXC), or set key_store = \"file\""
    )),
  }
}

/// The decision when this system's built-in store cannot be reached in
/// this session. Windows refuses the Credential Manager to logons without
/// stored credentials (`ERROR_NO_SUCH_LOGON_SESSION`): an ssh login with a
/// key, a service, a task that runs without saving the password. That is
/// like a Linux session without a Secret Service: `auto` uses the key
/// file, `keyring` cannot work.
pub fn unreachable_store(mode: Mode) -> Result<bool, String> {
  match mode {
    Mode::File | Mode::Auto => Ok(false),
    Mode::Keyring => Err(format!(
      "key_store = \"keyring\" is set, but the {} cannot be reached in \
       this session (Windows does not offer it after an ssh login with a \
       key, for example); log in with your password, or set key_store = \
       \"file\"",
      keyring_name()
    )),
  }
}

/// Questions chook asks the D-Bus session bus. A trait so that tests can
/// answer them without a bus. Only Linux asks.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub trait SessionBus {
  /// The bus address from the environment, if any.
  fn address(&self) -> Option<String>;
  /// Whether `name` has an owner right now (never activates it).
  fn has_owner(&self, name: &str) -> Result<bool>;
}

/// True when a Secret Service is running. Without a usable bus address
/// the bus is not contacted at all; any error counts as "not running".
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn secret_service_running(bus: &dyn SessionBus) -> bool {
  match bus.address() {
    Some(a) if !a.trim().is_empty() && !a.starts_with("autolaunch:") => {
      bus.has_owner(SECRETS_NAME).unwrap_or(false)
    }
    _ => false,
  }
}

/// Checks a provider name used for a stored key (and for a new provider):
/// lowercase letters, digits, `-` and `_`, starting with a letter or a
/// digit, at most [`NAME_MAX`] characters. Such a name is a plain TOML
/// key and a safe file name on every system.
pub fn check_name(name: &str) -> Result<(), String> {
  if name.is_empty() {
    return Err("the name is empty".into());
  }
  if name.chars().count() > NAME_MAX {
    return Err(format!("the name is longer than {NAME_MAX} characters"));
  }
  let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
  if !name.chars().next().is_some_and(ok) {
    return Err(
      "the name must start with a lowercase letter or a digit".into(),
    );
  }
  if !name.chars().all(|c| ok(c) || c == '-' || c == '_') {
    return Err(
      "use only lowercase letters, digits, - and _ in the name".into(),
    );
  }
  const RESERVED: &[&str] = &["con", "prn", "aux", "nul"];
  let device = |prefix: &str| {
    name
      .strip_prefix(prefix)
      .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
  };
  if RESERVED.contains(&name) || device("com") || device("lpt") {
    return Err(format!("`{name}` is a reserved file name on Windows"));
  }
  Ok(())
}

/// How the store finds out about the credential store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
  /// Ask the system (the session bus on Linux).
  System,
  /// Act as if there were no credential store (tests).
  Never,
}

/// The key store as configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
  pub mode: Mode,
  /// Folder for key files; `None` when the system has no config folder.
  pub dir: Option<PathBuf>,
  pub probe: Probe,
}

/// The default folder for key files: `keys` next to the config file.
pub fn default_dir() -> Option<PathBuf> {
  crate::config::config_path().and_then(|p| p.parent().map(|d| d.join("keys")))
}

impl Store {
  /// The store described by the config file. In unit tests it never
  /// touches the session bus or the real config folder.
  pub fn from_config(file: &crate::config::FileConfig) -> Store {
    let mode = file.key_store.unwrap_or_default();
    if cfg!(test) {
      Store {
        mode,
        dir: None,
        probe: Probe::Never,
      }
    } else {
      Store {
        mode,
        dir: default_dir(),
        probe: Probe::System,
      }
    }
  }

  /// A file-only store in `dir`.
  #[cfg(test)]
  pub fn files(dir: &Path) -> Store {
    Store {
      mode: Mode::File,
      dir: Some(dir.to_path_buf()),
      probe: Probe::Never,
    }
  }

  /// Whether the credential store is used; see [`use_keyring`].
  pub fn keyring(&self) -> Result<bool, String> {
    match self.probe {
      Probe::Never => use_keyring(self.mode, false, || false),
      Probe::System => {
        if self.mode != Mode::File && !system::reachable() {
          return unreachable_store(self.mode);
        }
        use_keyring(self.mode, cfg!(any(windows, target_os = "macos")), || {
          system::running()
        })
      }
    }
  }

  fn keyring_ok(&self) -> bool {
    self.keyring().unwrap_or(false)
  }

  fn files_ok(&self) -> bool {
    self.mode != Mode::Keyring
  }

  /// The key file of `account`.
  pub fn file_path(&self, account: &str) -> Option<PathBuf> {
    check_name(account).ok()?;
    self.dir.as_ref().map(|d| d.join(account))
  }

  /// Where the key of `account` is, if there is one. Never asks for a
  /// password or unlocks anything.
  pub fn locate(&self, account: &str) -> Option<Place> {
    if self.keyring_ok() && system::exists(account) {
      return Some(Place::Keyring);
    }
    if self.files_ok() {
      let path = self.file_path(account)?;
      if path.is_file() {
        return Some(Place::File(path));
      }
    }
    None
  }

  /// The key of `account` and where it came from. Reading from a locked
  /// keyring may make the keyring ask its owner to unlock it.
  pub fn get(&self, account: &str) -> Result<Option<(String, Place)>> {
    if self.keyring_ok()
      && let Some(key) = system::get(account)?
    {
      return Ok(Some((key, Place::Keyring)));
    }
    if !self.files_ok() {
      return Ok(None);
    }
    let Some(path) = self.file_path(account) else {
      return Ok(None);
    };
    match std::fs::read_to_string(&path) {
      Ok(text) => {
        let key = text.trim().to_string();
        if key.is_empty() {
          bail!("stored key file {} is empty", path.display());
        }
        Ok(Some((key, Place::File(path))))
      }
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
      Err(e) => Err(e)
        .with_context(|| format!("cannot read stored key {}", path.display())),
    }
  }

  /// Stores `key` for `account`: in the credential store if it is used,
  /// else in a file. Returns where it went.
  pub fn save(&self, account: &str, key: &str) -> Result<Place> {
    check_name(account).map_err(|e| anyhow!("cannot store a key: {e}"))?;
    if self.keyring().map_err(|e| anyhow!(e))? {
      system::set(account, key)?;
      return Ok(Place::Keyring);
    }
    self.save_to_file(account, key)
  }

  /// Stores `key` for `account` in its key file.
  pub fn save_to_file(&self, account: &str, key: &str) -> Result<Place> {
    check_name(account).map_err(|e| anyhow!("cannot store a key: {e}"))?;
    let path = self
      .file_path(account)
      .context("this system has no config folder to keep the key in")?;
    write_private(&path, key)?;
    Ok(Place::File(path))
  }

  /// Removes the key of `account` from every place it is in.
  pub fn delete(&self, account: &str) -> Result<Vec<Place>> {
    let mut removed = Vec::new();
    if self.keyring_ok() && system::delete(account)? {
      removed.push(Place::Keyring);
    }
    if let Some(path) = self.file_path(account)
      && path.is_file()
    {
      std::fs::remove_file(&path)
        .with_context(|| format!("cannot remove {}", path.display()))?;
      removed.push(Place::File(path));
    }
    Ok(removed)
  }
}

/// Writes `key` to `path` so that only the user can read it: the folder
/// is created with 0700 (and set to it if it exists), the file is written
/// as 0600 next to it and then renamed into place.
pub fn write_private(path: &Path, key: &str) -> Result<()> {
  let dir = path.parent().context("key file has no folder")?;
  create_private_dir(dir)?;
  let tmp = dir.join(format!(
    ".{}.tmp",
    path.file_name().unwrap_or_default().to_string_lossy()
  ));
  let mut options = std::fs::OpenOptions::new();
  options.write(true).create(true).truncate(true);
  #[cfg(unix)]
  {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
  }
  let written = (|| -> std::io::Result<()> {
    use std::io::Write;
    let mut file = options.open(&tmp)?;
    // The mode only applies to new files; a leftover temp file keeps its
    // own, so set it explicitly.
    #[cfg(unix)]
    {
      use std::os::unix::fs::PermissionsExt;
      file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(key.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
  })();
  if written.is_err() {
    let _ = std::fs::remove_file(&tmp);
  }
  written.with_context(|| format!("cannot write {}", path.display()))
}

fn create_private_dir(dir: &Path) -> Result<()> {
  let mut builder = std::fs::DirBuilder::new();
  builder.recursive(true);
  #[cfg(unix)]
  {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    builder.mode(0o700);
    builder
      .create(dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
      .with_context(|| format!("cannot protect {}", dir.display()))?;
  }
  #[cfg(not(unix))]
  builder
    .create(dir)
    .with_context(|| format!("cannot create {}", dir.display()))?;
  // Windows: the key folder lies in the data folder, which a sandboxed
  // session may use; sealed, it never inherits that access.
  crate::config::seal_on_windows(dir)
    .with_context(|| format!("cannot protect {}", dir.display()))?;
  Ok(())
}

/// The credential store itself, through the `keyring` crate.
mod system {
  use anyhow::{Result, anyhow};

  use super::SERVICE;

  fn entry(account: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, account)
      .map_err(|e| anyhow!("system keyring: {e}"))
  }

  pub fn get(account: &str) -> Result<Option<String>> {
    match entry(account)?.get_password() {
      Ok(key) => Ok(Some(key.trim().to_string())),
      Err(keyring::Error::NoEntry) => Ok(None),
      Err(e) => Err(anyhow!("cannot read the key from the keyring: {e}")),
    }
  }

  pub fn set(account: &str, key: &str) -> Result<()> {
    entry(account)?
      .set_password(key)
      .map_err(|e| anyhow!("cannot save the key in the keyring: {e}"))
  }

  /// True when there was an entry to delete.
  pub fn delete(account: &str) -> Result<bool> {
    match entry(account)?.delete_credential() {
      Ok(()) => Ok(true),
      Err(keyring::Error::NoEntry) => Ok(false),
      Err(e) => Err(anyhow!("cannot remove the key from the keyring: {e}")),
    }
  }

  /// Whether a Secret Service is running. Asked once per process.
  #[cfg(target_os = "linux")]
  pub fn running() -> bool {
    static RUNNING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *RUNNING.get_or_init(|| super::secret_service_running(&bus::Session))
  }

  #[cfg(not(target_os = "linux"))]
  pub fn running() -> bool {
    false
  }

  /// Whether the Credential Manager can be used in this session: reading
  /// an entry that does not exist says "not found" where it can, and
  /// `ERROR_NO_SUCH_LOGON_SESSION` (`NoStorageAccess`) where it cannot.
  /// Asked once per process.
  #[cfg(windows)]
  pub fn reachable() -> bool {
    static REACHABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *REACHABLE.get_or_init(|| {
      let probe = keyring::Entry::new(SERVICE, "chook-probe")
        .and_then(|e| e.get_password());
      !matches!(probe, Err(keyring::Error::NoStorageAccess(_)))
    })
  }

  /// Elsewhere the store is either there or, on Linux, asked about with
  /// [`running`].
  #[cfg(not(windows))]
  pub fn reachable() -> bool {
    true
  }

  /// Whether `account` has an entry, without unlocking anything.
  #[cfg(target_os = "linux")]
  pub fn exists(account: &str) -> bool {
    bus::search(account).unwrap_or(false)
  }

  /// Windows and macOS read entries without asking (for chook's own).
  #[cfg(not(target_os = "linux"))]
  pub fn exists(account: &str) -> bool {
    matches!(get(account), Ok(Some(_)))
  }

  #[cfg(target_os = "linux")]
  mod bus {
    use std::collections::HashMap;
    use std::time::Duration;

    use anyhow::{Context, Result};
    use dbus::Message;
    use dbus::blocking::Connection;
    use dbus::strings::Path;

    use super::super::{SECRETS_NAME, SERVICE, SessionBus};

    const TIMEOUT: Duration = Duration::from_secs(3);
    const ADDRESS_ENV: &str = "DBUS_SESSION_BUS_ADDRESS";

    /// The real session bus.
    pub struct Session;

    /// Connects to exactly the address in the environment: libdbus
    /// never autolaunches a bus this way.
    fn connect() -> Result<Connection> {
      let address = Session
        .address()
        .context("no session bus address in the environment")?;
      Connection::new_address(&address).context("cannot reach the session bus")
    }

    impl SessionBus for Session {
      fn address(&self) -> Option<String> {
        std::env::var(ADDRESS_ENV)
          .ok()
          .filter(|a| !a.trim().is_empty())
      }

      fn has_owner(&self, name: &str) -> Result<bool> {
        let conn = connect()?;
        let proxy = conn.with_proxy(
          "org.freedesktop.DBus",
          "/org/freedesktop/DBus",
          TIMEOUT,
        );
        let (owned,): (bool,) =
          proxy.method_call("org.freedesktop.DBus", "NameHasOwner", (name,))?;
        Ok(owned)
      }
    }

    /// Looks for chook's item of `account` with `SearchItems`, which lists
    /// locked items too and never prompts. The message is sent with
    /// auto-start off, so it cannot activate a Secret Service.
    pub fn search(account: &str) -> Result<bool> {
      let conn = connect()?;
      let mut msg = Message::new_method_call(
        SECRETS_NAME,
        "/org/freedesktop/secrets",
        "org.freedesktop.Secret.Service",
        "SearchItems",
      )
      .map_err(anyhow::Error::msg)?;
      msg.set_auto_start(false);
      let attributes: HashMap<&str, &str> =
        HashMap::from([("service", SERVICE), ("username", account)]);
      let msg = msg.append1(attributes);
      let reply = conn.channel().send_with_reply_and_block(msg, TIMEOUT)?;
      let (unlocked, locked): (Vec<Path>, Vec<Path>) = reply.read2()?;
      Ok(!unlocked.is_empty() || !locked.is_empty())
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  struct FakeBus {
    address: Option<&'static str>,
    owned: Result<bool, &'static str>,
    asked: std::cell::Cell<usize>,
  }

  impl SessionBus for FakeBus {
    fn address(&self) -> Option<String> {
      self.address.map(str::to_string)
    }

    fn has_owner(&self, name: &str) -> Result<bool> {
      assert_eq!(name, SECRETS_NAME);
      self.asked.set(self.asked.get() + 1);
      self.owned.map_err(|e| anyhow!(e))
    }
  }

  fn bus(
    address: Option<&'static str>,
    owned: Result<bool, &'static str>,
  ) -> FakeBus {
    FakeBus {
      address,
      owned,
      asked: std::cell::Cell::new(0),
    }
  }

  #[test]
  fn secret_service_must_already_own_its_name() {
    let addr = Some("unix:path=/run/user/1000/bus");
    assert!(secret_service_running(&bus(addr, Ok(true))));
    // Installed but not running (KWallet that would be activated): no.
    assert!(!secret_service_running(&bus(addr, Ok(false))));
    assert!(!secret_service_running(&bus(addr, Err("bus gone"))));
  }

  #[test]
  fn no_bus_address_means_no_bus_contact() {
    for address in [None, Some(""), Some("  "), Some("autolaunch:")] {
      let b = bus(address, Ok(true));
      assert!(!secret_service_running(&b), "{address:?}");
      assert_eq!(b.asked.get(), 0, "contacted the bus for {address:?}");
    }
  }

  #[test]
  fn keyring_decision_follows_the_setting() {
    let never = || -> bool { panic!("must not ask the bus") };
    assert_eq!(use_keyring(Mode::File, false, never), Ok(false));
    assert_eq!(use_keyring(Mode::File, true, never), Ok(false));
    assert_eq!(use_keyring(Mode::Auto, true, never), Ok(true));
    assert_eq!(use_keyring(Mode::Keyring, true, never), Ok(true));
    assert_eq!(use_keyring(Mode::Auto, false, || true), Ok(true));
    assert_eq!(use_keyring(Mode::Auto, false, || false), Ok(false));
    assert_eq!(use_keyring(Mode::Keyring, false, || true), Ok(true));
    let err = use_keyring(Mode::Keyring, false, || false).unwrap_err();
    assert!(err.contains("no Secret Service is running"), "{err}");
    assert!(err.contains("key_store = \"file\""), "{err}");
  }

  #[test]
  fn an_unreachable_credential_manager_means_the_key_file() {
    assert_eq!(unreachable_store(Mode::Auto), Ok(false));
    assert_eq!(unreachable_store(Mode::File), Ok(false));
    let err = unreachable_store(Mode::Keyring).unwrap_err();
    assert!(err.contains("cannot be reached"), "{err}");
    assert!(err.contains("key_store = \"file\""), "{err}");
  }

  #[test]
  fn tests_never_use_the_system_store() {
    let store = Store::from_config(&Default::default());
    assert_eq!(store.probe, Probe::Never);
    assert_eq!(store.dir, None);
    assert_eq!(store.keyring(), Ok(false));
  }

  #[test]
  fn names() {
    for good in ["work", "my-gateway", "llm_2", "0x"] {
      assert_eq!(check_name(good), Ok(()), "{good}");
    }
    for bad in [
      "", "Work", "-x", "_x", "a b", "a/b", "..", "a.b", "ä", "con", "nul",
      "com1", "lpt9",
    ] {
      assert!(check_name(bad).is_err(), "{bad:?} accepted");
    }
    assert!(check_name(&"a".repeat(NAME_MAX)).is_ok());
    assert!(check_name(&"a".repeat(NAME_MAX + 1)).is_err());
    assert!(check_name("com10").is_ok());
  }

  #[test]
  fn file_store_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let keys = dir.path().join("chook").join("keys");
    let store = Store::files(&keys);
    assert_eq!(store.locate("work"), None);
    assert_eq!(store.get("work").unwrap(), None);
    let place = store.save("work", "sk-one").unwrap();
    assert_eq!(place, Place::File(keys.join("work")));
    assert_eq!(store.locate("work"), Some(place.clone()));
    assert_eq!(
      store.get("work").unwrap(),
      Some(("sk-one".to_string(), place.clone()))
    );
    // Saving again replaces the key.
    store.save("work", "sk-two").unwrap();
    assert_eq!(store.get("work").unwrap().unwrap().0, "sk-two");
    assert_eq!(store.delete("work").unwrap(), vec![place]);
    assert_eq!(store.locate("work"), None);
    assert!(store.delete("work").unwrap().is_empty());
    // Names that are not safe file names are never used as paths.
    assert!(store.save("../evil", "k").is_err());
    assert_eq!(store.file_path("../evil"), None);
  }

  #[cfg(unix)]
  #[test]
  fn key_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let keys = dir.path().join("keys");
    // An existing folder with loose permissions is tightened.
    std::fs::create_dir(&keys).unwrap();
    std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o755))
      .unwrap();
    // So is a leftover temp file.
    std::fs::write(keys.join(".work.tmp"), "old").unwrap();
    std::fs::set_permissions(
      keys.join(".work.tmp"),
      std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    Store::files(&keys).save("work", "sk-secret").unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode();
    assert_eq!(mode(&keys) & 0o777, 0o700);
    assert_eq!(mode(&keys.join("work")) & 0o777, 0o600);
    assert!(!keys.join(".work.tmp").exists());
    assert_eq!(
      std::fs::read_to_string(keys.join("work")).unwrap(),
      "sk-secret\n"
    );
  }

  #[test]
  fn keyring_only_store_ignores_files() {
    let dir = tempfile::tempdir().unwrap();
    let files = Store::files(dir.path());
    files.save("work", "sk-file").unwrap();
    let keyring_only = Store {
      mode: Mode::Keyring,
      ..files
    };
    assert_eq!(keyring_only.locate("work"), None);
    assert_eq!(keyring_only.get("work").unwrap(), None);
    let err = keyring_only.save("work", "k").unwrap_err().to_string();
    assert!(err.contains("no Secret Service is running"), "{err}");
  }
}
