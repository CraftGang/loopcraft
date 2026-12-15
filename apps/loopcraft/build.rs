//! Windows resources, and the build-time channel and version baked into the binary.
//!
//! `LOOPCRAFT_BUILD_CHANNEL=nightly-v1` selects the Launcher's nightly-v1 flavor: it must come
//! with an exact `LOOPCRAFT_VERSION` feed identity (`X.Y.Z-nightly.YYYYMMDD.<run>.<attempt>.g<sha12>`)
//! plus the matching `LOOPCRAFT_BUILD_SHA` and `LOOPCRAFT_BUILD_DATE`. Unset, empty or `stable`
//! is the stable build; anything else is a build error, so a runtime environment cannot promote it.
//!
//! The icon and VERSIONINFO go into `loopcraft.exe` only. A missing resource compiler is a
//! warning, so a cross-compile from macOS or Linux still links, unless `LOOPCRAFT_REQUIRE_WINRES=1`
//! (set by the release workflow) turns it into an error.

#[path = "src/build_channel.rs"]
mod build_channel;

fn die(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1);
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=LOOPCRAFT_BUILD_CHANNEL");
    println!("cargo:rerun-if-env-changed=LOOPCRAFT_VERSION");
    println!("cargo:rerun-if-env-changed=LOOPCRAFT_OVERRIDE_VERSION");
    println!("cargo:rerun-if-env-changed=LOOPCRAFT_BUILD_SHA");
    println!("cargo:rerun-if-env-changed=LOOPCRAFT_BUILD_DATE");
    println!("cargo:rustc-check-cfg=cfg(loopcraft_nightly_v1)");
    let nightly = match std::env::var("LOOPCRAFT_BUILD_CHANNEL").as_deref() {
        Ok("nightly-v1") => {
            println!("cargo:rustc-cfg=loopcraft_nightly_v1");
            true
        }
        Ok("stable" | "") | Err(std::env::VarError::NotPresent) => false,
        Ok(_) | Err(std::env::VarError::NotUnicode(_)) => die("unsupported LOOPCRAFT_BUILD_CHANNEL (expected stable or nightly-v1)"),
    };
    let built_version = if nightly {
        let prepared = std::env::var("LOOPCRAFT_VERSION").ok();
        let overridden = std::env::var("LOOPCRAFT_OVERRIDE_VERSION").ok();
        if let (Some(prepared), Some(overridden)) = (&prepared, &overridden)
            && prepared != overridden
        {
            die("LOOPCRAFT_VERSION and LOOPCRAFT_OVERRIDE_VERSION disagree");
        }
        let Some(version) = overridden.or(prepared) else {
            die("nightly-v1 requires an explicit LOOPCRAFT_VERSION feed identity");
        };
        if !build_channel::is_nightly_version(&version) {
            die("nightly-v1 requires LOOPCRAFT_VERSION to be X.Y.Z-nightly.YYYYMMDD.<run>.<attempt>.g<sha12>");
        }
        let sha = std::env::var("LOOPCRAFT_BUILD_SHA").unwrap_or_default();
        if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            die("nightly-v1 requires LOOPCRAFT_BUILD_SHA to be the 40-hex source commit");
        }
        if build_channel::nightly_commit(&version) != Some(&sha[..12]) {
            die("LOOPCRAFT_VERSION names a different commit than LOOPCRAFT_BUILD_SHA");
        }
        let date = std::env::var("LOOPCRAFT_BUILD_DATE").unwrap_or_default();
        let digits: Vec<char> = date.chars().filter(|c| c.is_ascii_digit()).collect();
        if date.len() != 10 || date.as_bytes()[4] != b'-' || date.as_bytes()[7] != b'-' || digits.iter().collect::<String>() != date.replace('-', "") {
            die("nightly-v1 requires LOOPCRAFT_BUILD_DATE as YYYY-MM-DD");
        }
        if build_channel::nightly_date_digits(&version) != Some(&date.replace('-', "")) {
            die("LOOPCRAFT_VERSION names a different date than LOOPCRAFT_BUILD_DATE");
        }
        println!("cargo:rustc-env=LOOPCRAFT_NIGHTLY_COMMIT={sha}");
        println!("cargo:rustc-env=LOOPCRAFT_BUILD_DATE={date}");
        version
    } else {
        std::env::var("CARGO_PKG_VERSION").unwrap_or_default()
    };
    println!("cargo:rustc-env=LOOPCRAFT_BUILT_VERSION={built_version}");

    println!("cargo:rerun-if-changed=../../assets/app-icon/loopcraft.ico");
    println!("cargo:rerun-if-changed=../../assets/app-icon/loopcraft-nightly.ico");
    println!("cargo:rerun-if-env-changed=LOOPCRAFT_REQUIRE_WINRES");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon(build_channel::windows_icon_path(nightly))
        .set("ProductName", if nightly { "LoopCraft Nightly" } else { "LoopCraft" })
        .set("FileDescription", if nightly { "LoopCraft Nightly music workstation" } else { "LoopCraft music workstation" })
        .set("CompanyName", "Learning Machines LLC")
        .set("LegalCopyright", "Copyright (c) 2026 ArtCraft Team and the LoopCraft contributors. MIT OR Apache-2.0.")
        .set("OriginalFilename", "loopcraft.exe")
        .set("InternalName", "loopcraft");
    if nightly {
        // The Launcher verifies the PE ProductVersion against the exact feed identity, not FileVersion.
        res.set("ProductVersion", &built_version);
    }
    if let Err(e) = res.compile() {
        if std::env::var_os("LOOPCRAFT_REQUIRE_WINRES").is_some() {
            die(&format!("embedding Windows resources failed: {e}"));
        }
        println!("cargo:warning=loopcraft.exe built without icon/version resources: {e}");
    }
}
