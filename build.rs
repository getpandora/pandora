use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/pandora.ico");
    println!("cargo:rerun-if-changed=assets/pandora.manifest");
    println!("cargo:rerun-if-env-changed=GITHUB_RUN_NUMBER");
    println!("cargo:rerun-if-env-changed=BUILD_NUMBER");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets CARGO_MANIFEST_DIR"));
    let icon_path = manifest_dir.join("assets/pandora.ico");
    let manifest_path = manifest_dir.join("assets/pandora.manifest");

    let version = [
        package_version_component("CARGO_PKG_VERSION_MAJOR"),
        package_version_component("CARGO_PKG_VERSION_MINOR"),
        package_version_component("CARGO_PKG_VERSION_PATCH"),
    ];
    let build = ci_build_number();
    let windows_version = format!("{}.{}.{}.{}", version[0], version[1], version[2], build);
    let numeric_version = (version[0] << 48) | (version[1] << 32) | (version[2] << 16) | build;
    let authors = env::var("CARGO_PKG_AUTHORS").unwrap_or_default();

    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon(
            icon_path
                .to_str()
                .expect("Cargo's manifest directory must be valid UTF-8"),
        )
        .set_language(0x0409)
        .set_manifest_file(
            manifest_path
                .to_str()
                .expect("Cargo's manifest directory must be valid UTF-8"),
        )
        .set("Authors", &authors)
        .set("FileVersion", &windows_version)
        .set("ProductVersion", &windows_version)
        .set_version_info(winresource::VersionInfo::FILEVERSION, numeric_version)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, numeric_version);
    resource
        .compile()
        .expect("could not embed the Pandora icon into the Windows executable");
}

fn package_version_component(variable: &str) -> u64 {
    env::var(variable)
        .unwrap_or_else(|error| panic!("Cargo did not set {variable}: {error}"))
        .parse::<u16>()
        .unwrap_or_else(|error| {
            panic!("invalid numeric Cargo version component {variable}: {error}")
        })
        .into()
}

fn ci_build_number() -> u64 {
    let raw = env::var("GITHUB_RUN_NUMBER")
        .or_else(|_| env::var("BUILD_NUMBER"))
        .unwrap_or_else(|_| "0".to_string());
    raw.parse::<u16>()
        .unwrap_or_else(|error| {
            panic!("CI build number '{raw}' must be between 0 and 65535: {error}")
        })
        .into()
}
