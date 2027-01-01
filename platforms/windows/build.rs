fn main() {
    // Nothing to embed anywhere but Windows, where this crate is only a stub.
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    println!("cargo:rerun-if-changed=res/app.rc");
    println!("cargo:rerun-if-changed=res/app.manifest");
    println!("cargo:rerun-if-changed=res/app.ico");
    println!("cargo:rerun-if-changed=res/files.ico");
    println!("cargo:rerun-if-changed=res/files");
    // The version in the file's properties, from the workspace version.
    let v = env!("CARGO_PKG_VERSION");
    let n: Vec<&str> = v.split('.').collect();
    let comma = format!("VER_COMMA={},{},{},0", n[0], n.get(1).unwrap_or(&"0"), n.get(2).unwrap_or(&"0"));
    let text = format!("VER_TEXT=\"{v}\"");
    embed_resource::compile("res/app.rc", [comma.as_str(), text.as_str()]).manifest_required().unwrap();

    // Windows loads every library an exe names before its first line runs, one after another.
    // These are big, and each is only needed later or on another thread: the graphics stack is
    // loaded by the thread that makes the device, while the window opens and the photo decodes;
    // Media Foundation only for videos; the shader compiler only for 3D models; WinHTTP only when
    // looking for a new version. Loading them when
    // they're first called takes that time off every start.
    // The restart manager is small, but brings in others by name, and loaded this late it can only
    // find Windows' own. See `src/system.rs`.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        for dll in ["d3d11.dll", "d2d1.dll", "dwrite.dll", "d3dcompiler_47.dll", "mfplat.dll", "mfreadwrite.dll", "propsys.dll", "winhttp.dll", "rstrtmgr.dll"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        // Every library the exe names comes from Windows' own folder. See `src/system.rs`.
        println!("cargo:rustc-link-arg=/DEPENDENTLOADFLAG:0x800");
    }
}
