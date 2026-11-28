//! Embeds the icon into chook-gui.exe when building for Windows, the same
//! way crates/chook/build.rs does for chook.exe.
//!
//! The icon is cosmetic, so a missing resource compiler only prints a
//! warning: MSVC builds use rc.exe from the Windows SDK, MinGW builds the
//! compiler named by `RC_<target>` or `x86_64-w64-mingw32-windres`. The
//! release scripts set `RC_x86_64_pc_windows_gnu` to `llvm-windres`.

fn main() {
  println!("cargo:rerun-if-changed=../packaging/windows/chook-gui.rc");
  println!("cargo:rerun-if-changed=../packaging/icons/chook.ico");
  if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
    return;
  }
  if let Err(e) = embed_resource::compile(
    "../packaging/windows/chook-gui.rc",
    embed_resource::NONE,
  )
  .manifest_optional()
  {
    println!("cargo:warning=chook-gui.exe is built without its icon: {e}");
  }
}
