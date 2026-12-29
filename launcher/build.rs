fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-env-changed=FCLIENT_RELEASE_PUBLIC_KEY");
    println!("cargo:rerun-if-env-changed=FCLIENT_MINIMUM_RELEASE");
    println!("cargo:rerun-if-env-changed=FCLIENT_CHANNEL");
    println!("cargo:rustc-check-cfg=cfg(beta_channel)");
    let product = match std::env::var("FCLIENT_CHANNEL").as_deref() {
        Err(_) | Ok("" | "stable") => "FClient Launcher",
        Ok("beta") => {
            println!("cargo:rustc-cfg=beta_channel");
            "FClient Beta Launcher"
        }
        Ok(other) => panic!("FCLIENT_CHANNEL must be stable or beta, not {other}"),
    };
    // A typo here would ship a launcher that can never accept an update, so stop the build instead.
    if let Ok(key) = std::env::var("FCLIENT_RELEASE_PUBLIC_KEY") {
        assert!(key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()),
            "FCLIENT_RELEASE_PUBLIC_KEY must be exactly 64 hex characters");
        assert!(std::env::var("FCLIENT_MINIMUM_RELEASE").is_ok(),
            "Signed launcher builds require FCLIENT_MINIMUM_RELEASE");
    }
    if let Ok(version) = std::env::var("FCLIENT_MINIMUM_RELEASE") {
        let (base, rc) = version.split_once("-rc.").map_or((version.as_str(), None), |(a,b)| (a,Some(b)));
        let number = |part: &str| part.parse::<u64>().is_ok_and(|n| n.to_string() == part);
        assert!(base.split('.').count() == 3 && base.split('.').all(number)
            && if product == "FClient Beta Launcher" {
                rc.is_some_and(|n| number(n) && n != "0")
            } else { rc.is_none() },
            "FCLIENT_MINIMUM_RELEASE must match the launcher channel");
        assert!(std::env::var_os("FCLIENT_RELEASE_PUBLIC_KEY").is_some(),
            "FCLIENT_MINIMUM_RELEASE needs FCLIENT_RELEASE_PUBLIC_KEY");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico")
            .set("ProductName", product)
            .set("FileDescription", product)
            .set("OriginalFilename", "FClient-Launcher.exe");
        if let (Ok(key), Ok(floor)) = (std::env::var("FCLIENT_RELEASE_PUBLIC_KEY"), std::env::var("FCLIENT_MINIMUM_RELEASE")) {
            // A packaging check can read this directly without executing a downloaded EXE.
            res.set("Comments", &format!("FClient-pair-v1|{product}|{floor}|{key}|"));
        }
        res.compile().expect("couldn't embed the launcher icon (needs the Windows SDK's rc.exe)");
    }
}
