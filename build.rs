//! Embed a Windows version resource, application manifest and icon.
//!
//! The MinGW cross build otherwise has an empty resource directory and
//! declares the Windows XP subsystem. Defender's machine-learning scan
//! treats that shape as Trojan:Win32/Wacatac.B!ml.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon/amber.ico");
    println!("cargo:rerun-if-env-changed=WINDRES");
    println!("cargo:rerun-if-env-changed=AMBER_NEEDS_ICON");
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    // Numbers alone: "1.2.3-beta" is 1, 2 and 3 here.
    let mut numbers = version.split('.').map(|part| {
        let digits = part.find(|c: char| !c.is_ascii_digit());
        match &part[..digits.unwrap_or(part.len())] {
            "" => "0",
            number => number,
        }
    });
    let major = numbers.next().unwrap_or("0");
    let minor = numbers.next().unwrap_or("0");
    let patch = numbers.next().unwrap_or("0");
    let ver_comma = format!("{major},{minor},{patch},0");
    let ver_dot = format!("{major}.{minor}.{patch}.0");

    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let manifest_path = out.join("amber.manifest");
    let rc_path = out.join("amber.rc");
    let obj_path = out.join("amber-res.o");

    let manifest = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="com.krickatthedisco.amber" version="{ver_dot}" processorArchitecture="amd64"/>
  <description>Amber resin slicer</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#
    );
    fs::write(&manifest_path, manifest).expect("write manifest");

    let manifest_rc = manifest_path.display().to_string().replace('\\', "/");
    let icon = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("icon")
        .join("amber.ico");
    let icon_rc = icon.display().to_string().replace('\\', "/");
    let rc = format!(
        r#"
1 VERSIONINFO
FILEVERSION {ver_comma}
PRODUCTVERSION {ver_comma}
FILEFLAGSMASK 0x3f
FILEFLAGS 0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Tyler Krick\0"
      VALUE "FileDescription", "Amber resin slicer\0"
      VALUE "FileVersion", "{ver_dot}\0"
      VALUE "InternalName", "amber\0"
      VALUE "LegalCopyright", "MIT License\0"
      VALUE "OriginalFilename", "amber.exe\0"
      VALUE "ProductName", "Amber\0"
      VALUE "ProductVersion", "{ver_dot}\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END

1 24 "{manifest_rc}"
1 ICON "{icon_rc}"
"#
    );
    fs::write(&rc_path, rc).expect("write rc");

    // The one named, or whichever of the usual ones is there.
    let named = env::var("WINDRES").ok();
    let usual = ["x86_64-w64-mingw32-windres", "windres", "llvm-windres"];
    let tools: Vec<&str> = match &named {
        Some(tool) => vec![tool],
        None => usual.to_vec(),
    };
    for tool in &tools {
        let run = Command::new(tool)
            .arg("-O")
            .arg("coff")
            .arg("-i")
            .arg(&rc_path)
            .arg("-o")
            .arg(&obj_path)
            .status();
        match run {
            Err(_) => continue,
            Ok(status) if status.success() => {
                println!("cargo:rustc-link-arg={}", obj_path.display());
                return;
            }
            Ok(_) => panic!("{tool} failed to embed the Windows version resource"),
        }
    }
    // Good enough to work on Amber with, but not to hand out: Defender
    // takes a program without them for malware.
    let missing = format!("no windres found ({})", tools.join(", "));
    if env::var_os("AMBER_NEEDS_ICON").is_some() || named.is_some() {
        panic!("{missing}");
    }
    println!("cargo:warning={missing}: amber.exe gets no icon and no version details");
}
