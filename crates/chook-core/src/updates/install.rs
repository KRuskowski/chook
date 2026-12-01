//! How this chook was installed, and so how it is updated and which file
//! of a release it needs.

use std::path::{Path, PathBuf};

/// The ways chook can be installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Install {
  /// The AppImage file (Linux), with chook and the desktop app.
  AppImage { file: PathBuf },
  /// The Debian package. `gui`: chook-gui's package is installed too;
  /// `repo`: chook's apt repository is set up.
  Deb { gui: bool, repo: bool },
  /// The MSI installed for the user alone, in `dir`.
  MsiUser { dir: PathBuf, gui: bool },
  /// The MSI installed for everyone on the computer: only an
  /// administrator can update it.
  MsiMachine,
  /// Unpacked from the Windows zip into `dir` (with chook-gui.exe when
  /// `gui`).
  Zip { dir: PathBuf, gui: bool },
  /// The Linux archive, `cargo install`, a build of one's own: no updater.
  Other,
}

/// The `UpgradeCode` of chook's MSI (packaging/windows/chook.wxs).
pub const MSI_UPGRADE_CODE: &str = "{4FA11303-5328-4C07-9645-012D08ED5754}";
/// The component of chook.exe in the MSI.
pub const MSI_EXE_COMPONENT: &str = "{449B0AF0-9D59-4C0E-905E-D4C79688E532}";
/// What the apt repository's source line contains.
pub const APT_REPO: &str = "kruskowski.github.io/chook/apt";

impl Install {
  /// This program's installation.
  pub fn detect() -> Install {
    let Ok(exe) = std::env::current_exe() else {
      return Install::Other;
    };
    let exe = crate::paths::canonical(&exe).unwrap_or(exe);
    #[cfg(windows)]
    {
      windows_install(&exe)
    }
    #[cfg(not(windows))]
    {
      linux_install(&exe, |n| std::env::var_os(n), Path::new("/"))
    }
  }

  /// True when chook can put an update in place by itself.
  pub fn automatic(&self) -> bool {
    matches!(
      self,
      Install::AppImage { .. } | Install::MsiUser { .. } | Install::Zip { .. }
    )
  }

  /// The release files this installation needs for `version`.
  pub fn assets(&self, version: &str) -> Vec<String> {
    let arch = std::env::consts::ARCH;
    match self {
      Install::AppImage { .. } => {
        vec![format!("chook-{version}-{arch}.AppImage")]
      }
      Install::Deb { gui, .. } => {
        let deb_arch = if arch == "aarch64" { "arm64" } else { "amd64" };
        let v = deb_version(version);
        let mut files = vec![format!("chook_{v}_{deb_arch}.deb")];
        if *gui && deb_arch == "amd64" {
          files.push(format!("chook-gui_{v}_{deb_arch}.deb"));
        }
        files
      }
      Install::MsiUser { .. } => vec![format!("chook-{version}-x86_64.msi")],
      Install::Zip { gui: true, .. } => {
        vec![format!("chook-gui-{version}-x86_64-windows.zip")]
      }
      Install::Zip { gui: false, .. } => {
        vec![format!("chook-{version}-x86_64-windows.zip")]
      }
      Install::MsiMachine | Install::Other => Vec::new(),
    }
  }

  /// What the user does to get a new version, for the note about it.
  pub fn how(&self) -> String {
    match self {
      Install::AppImage { .. }
      | Install::MsiUser { .. }
      | Install::Zip { .. } => "Run `chook update` to install it now.".into(),
      Install::Deb { repo: true, .. } => {
        "Update it with `sudo apt update && sudo apt upgrade`.".into()
      }
      Install::Deb { repo: false, .. } => {
        "Run `chook update` to download and check it.".into()
      }
      Install::MsiMachine => "chook is installed for all users of this \
                              computer: ask your administrator, or run the \
                              new MSI as administrator."
        .into(),
      Install::Other => "Download it from the release page.".into(),
    }
  }

  /// A short name for programs: `appimage`, `deb`, `msi-user`,
  /// `msi-machine`, `zip` or `other`.
  pub fn kind(&self) -> &'static str {
    match self {
      Install::AppImage { .. } => "appimage",
      Install::Deb { .. } => "deb",
      Install::MsiUser { .. } => "msi-user",
      Install::MsiMachine => "msi-machine",
      Install::Zip { .. } => "zip",
      Install::Other => "other",
    }
  }

  /// The installation as the protocol reports it.
  pub fn info(&self) -> chook_protocol::InstallInfo {
    chook_protocol::InstallInfo {
      kind: self.kind().into(),
      label: self.describe().into(),
      automatic: self.automatic(),
    }
  }

  /// A few words for messages: "the AppImage", "the Debian package".
  pub fn describe(&self) -> &'static str {
    match self {
      Install::AppImage { .. } => "the AppImage",
      Install::Deb { .. } => "the Debian package",
      Install::MsiUser { .. } => "the Windows installer (for you alone)",
      Install::MsiMachine => "the Windows installer (for all users)",
      Install::Zip { .. } => "the Windows zip",
      Install::Other => "an archive or a build of your own",
    }
  }
}

/// The version as the Debian package spells it: `1.2.0~rc.1-1`.
pub fn deb_version(version: &str) -> String {
  format!("{}-1", version.replace('-', "~"))
}

/// Linux: the AppImage when this program runs from one, the Debian
/// package when dpkg lists it, else something else. `root` is `/`
/// except in tests.
#[cfg(not(windows))]
pub fn linux_install(
  exe: &Path,
  env: impl Fn(&str) -> Option<std::ffi::OsString>,
  root: &Path,
) -> Install {
  // The AppImage runtime sets APPIMAGE (the file) and APPDIR (where it
  // is mounted). A chook started from a program that runs from an
  // AppImage inherits them, so this program must lie inside APPDIR.
  if let (Some(file), Some(dir)) = (env("APPIMAGE"), env("APPDIR")) {
    let file = PathBuf::from(file);
    let dir = crate::paths::canonical(Path::new(&dir)).unwrap_or(dir.into());
    if exe.starts_with(&dir) && file.is_file() {
      return Install::AppImage { file };
    }
  }
  let info = root.join("var/lib/dpkg/info");
  let listed = |pkg: &str, path: &str| {
    let arch_names = [
      format!("{pkg}.list"),
      format!("{pkg}:amd64.list"),
      format!("{pkg}:arm64.list"),
    ];
    arch_names.iter().any(|n| {
      std::fs::read_to_string(info.join(n))
        .is_ok_and(|t| t.lines().any(|l| l.trim() == path))
    })
  };
  if exe == root.join("usr/bin/chook") && listed("chook", "/usr/bin/chook") {
    return Install::Deb {
      gui: listed("chook-gui", "/usr/bin/chook-gui"),
      repo: apt_repo_configured(root),
    };
  }
  Install::Other
}

/// True when an apt source names chook's repository.
#[cfg(not(windows))]
fn apt_repo_configured(root: &Path) -> bool {
  let mut files = vec![root.join("etc/apt/sources.list")];
  if let Ok(dir) = std::fs::read_dir(root.join("etc/apt/sources.list.d")) {
    files.extend(dir.flatten().map(|e| e.path()));
  }
  files.iter().any(|f| {
    std::fs::read_to_string(f).is_ok_and(|t| {
      t.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .any(|l| l.contains(APT_REPO))
    })
  })
}

/// Windows: the MSI install whose chook.exe this is (asked from Windows
/// Installer by the MSI's UpgradeCode), else the zip when the folder can
/// be written to.
#[cfg(windows)]
fn windows_install(exe: &Path) -> Install {
  let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
  let gui = dir.join("chook-gui.exe").is_file();
  if let Some(per_machine) = msi::installed_as(exe) {
    return if per_machine {
      Install::MsiMachine
    } else {
      Install::MsiUser { dir, gui }
    };
  }
  let probe = dir.join(format!(".chook-write-test-{}", std::process::id()));
  if std::fs::write(&probe, b"").is_ok() {
    let _ = std::fs::remove_file(&probe);
    return Install::Zip { dir, gui };
  }
  Install::Other
}

#[cfg(windows)]
mod msi {
  use std::os::windows::ffi::OsStrExt;
  use std::path::Path;

  use windows_sys::Win32::System::ApplicationInstallationAndServicing::{
    INSTALLPROPERTY_ASSIGNMENTTYPE, INSTALLSTATE_LOCAL,
    MsiEnumRelatedProductsW, MsiGetComponentPathW, MsiGetProductInfoW,
  };

  fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain([0]).collect()
  }

  /// When `exe` is the chook.exe of an installed chook MSI: whether it is
  /// installed per machine.
  pub fn installed_as(exe: &Path) -> Option<bool> {
    let upgrade = wide(super::MSI_UPGRADE_CODE);
    let component = wide(super::MSI_EXE_COMPONENT);
    for index in 0..16 {
      let mut product = [0u16; 39];
      let rc = unsafe {
        MsiEnumRelatedProductsW(
          upgrade.as_ptr(),
          0,
          index,
          product.as_mut_ptr(),
        )
      };
      if rc != 0 {
        break;
      }
      let mut buf = vec![0u16; 1024];
      let mut len = buf.len() as u32;
      let state = unsafe {
        MsiGetComponentPathW(
          product.as_ptr(),
          component.as_ptr(),
          buf.as_mut_ptr(),
          &mut len,
        )
      };
      if state != INSTALLSTATE_LOCAL {
        continue;
      }
      let path = String::from_utf16_lossy(&buf[..len as usize]);
      let path = crate::paths::canonical(Path::new(&path))
        .unwrap_or_else(|_| path.clone().into());
      if !same_path(&path, exe) {
        continue;
      }
      let mut value = [0u16; 16];
      let mut vlen = value.len() as u32;
      let rc = unsafe {
        MsiGetProductInfoW(
          product.as_ptr(),
          INSTALLPROPERTY_ASSIGNMENTTYPE,
          value.as_mut_ptr(),
          &mut vlen,
        )
      };
      let machine =
        rc == 0 && String::from_utf16_lossy(&value[..vlen as usize]) == "1";
      return Some(machine);
    }
    None
  }

  fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
  }
}

#[cfg(all(test, not(windows)))]
mod tests {
  use super::*;

  fn no_env(_: &str) -> Option<std::ffi::OsString> {
    None
  }

  #[test]
  fn an_appimage_is_recognised_only_from_inside_its_mount() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("chook.AppImage");
    std::fs::write(&file, b"x").unwrap();
    let mount = dir.path().join("mount");
    std::fs::create_dir_all(mount.join("usr/bin")).unwrap();
    let mount = crate::paths::canonical(&mount).unwrap();
    let env = |n: &str| match n {
      "APPIMAGE" => Some(file.clone().into_os_string()),
      "APPDIR" => Some(mount.clone().into_os_string()),
      _ => None,
    };
    let inside = mount.join("usr/bin/chook");
    assert_eq!(
      linux_install(&inside, env, Path::new("/nonexistent")),
      Install::AppImage { file: file.clone() }
    );
    // A chook from elsewhere that inherited the variables.
    assert_eq!(
      linux_install(
        Path::new("/usr/bin/chook"),
        env,
        Path::new("/nonexistent")
      ),
      Install::Other
    );
  }

  #[test]
  fn the_debian_package_and_its_repository_are_recognised() {
    let root = tempfile::tempdir().unwrap();
    let r = root.path();
    let exe = r.join("usr/bin/chook");
    assert_eq!(linux_install(&exe, no_env, r), Install::Other);
    std::fs::create_dir_all(r.join("var/lib/dpkg/info")).unwrap();
    std::fs::write(
      r.join("var/lib/dpkg/info/chook.list"),
      "/.\n/usr\n/usr/bin\n/usr/bin/chook\n",
    )
    .unwrap();
    assert_eq!(
      linux_install(&exe, no_env, r),
      Install::Deb {
        gui: false,
        repo: false
      }
    );
    std::fs::write(
      r.join("var/lib/dpkg/info/chook-gui:amd64.list"),
      "/usr/bin/chook-gui\n",
    )
    .unwrap();
    std::fs::create_dir_all(r.join("etc/apt/sources.list.d")).unwrap();
    std::fs::write(
      r.join("etc/apt/sources.list.d/other.list"),
      "# deb https://kruskowski.github.io/chook/apt stable main\n",
    )
    .unwrap();
    assert_eq!(
      linux_install(&exe, no_env, r),
      Install::Deb {
        gui: true,
        repo: false
      }
    );
    std::fs::write(
      r.join("etc/apt/sources.list.d/chook.sources"),
      "Types: deb\nURIs: https://kruskowski.github.io/chook/apt\n",
    )
    .unwrap();
    assert_eq!(
      linux_install(&exe, no_env, r),
      Install::Deb {
        gui: true,
        repo: true
      }
    );
  }

  #[test]
  fn each_installation_needs_its_own_file() {
    let arch = std::env::consts::ARCH;
    let app = Install::AppImage { file: "/x".into() };
    assert_eq!(
      app.assets("0.2.0"),
      [format!("chook-0.2.0-{arch}.AppImage")]
    );
    let deb = Install::Deb {
      gui: true,
      repo: false,
    };
    let d = if arch == "aarch64" { "arm64" } else { "amd64" };
    let mut want = vec![format!("chook_1.0.0~rc.1-1_{d}.deb")];
    if d == "amd64" {
      want.push("chook-gui_1.0.0~rc.1-1_amd64.deb".into());
    }
    assert_eq!(deb.assets("1.0.0-rc.1"), want);
    let msi = Install::MsiUser {
      dir: "C:\\x".into(),
      gui: true,
    };
    assert_eq!(msi.assets("0.2.0"), ["chook-0.2.0-x86_64.msi"]);
    let zip = Install::Zip {
      dir: "C:\\x".into(),
      gui: true,
    };
    assert_eq!(zip.assets("0.2.0"), ["chook-gui-0.2.0-x86_64-windows.zip"]);
    assert!(Install::MsiMachine.assets("0.2.0").is_empty());
    assert!(Install::Other.assets("0.2.0").is_empty());
    assert!(!Install::MsiMachine.automatic());
    assert!(Install::MsiMachine.how().contains("administrator"));
  }
}
