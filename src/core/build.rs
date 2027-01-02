use std::env;

/// The sandbox's system call filter needs libseccomp. APP_MANAGER_SECCOMP is "enabled", "disabled"
/// or "auto", which it also is when unset. Without the library there is no filter and the launcher
/// says so.
fn main() {
    println!("cargo::rerun-if-env-changed=APP_MANAGER_SECCOMP");
    println!("cargo::rustc-check-cfg=cfg(have_libseccomp)");
    let wanted = env::var("APP_MANAGER_SECCOMP").unwrap_or_default();
    if wanted == "disabled" {
        return;
    }
    // The first version that knows every call the filter blocks.
    match pkg_config::Config::new()
        .atleast_version("2.5.3")
        .probe("libseccomp")
    {
        Ok(_) => println!("cargo::rustc-cfg=have_libseccomp"),
        Err(error) if wanted == "enabled" => {
            panic!("libseccomp is required (APP_MANAGER_SECCOMP=enabled) but missing: {error}")
        }
        Err(_) => println!("cargo::warning=no libseccomp: that part of the sandbox is left out"),
    }
}
