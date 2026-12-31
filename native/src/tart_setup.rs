// Prepare a private Tart base on Apple Silicon. The host never accepts an SDK
// license. Publish the configuration only after a disposable clone boots.
use crate::accelerator::tart;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const VERSION: &str = "2.43.0";
const SHA256: &str = "5816bc7d7c292bea1255a0f6a394d3765b07fe776ed899cf8e8de4459a2c1411";
const IMAGE: &str = "ghcr.io/cirruslabs/macos-tahoe-base@sha256:f747a1980f560701c3f91ea5559371df4d12d2ff78a4b0bf34ba2d48135bb51a";
const SOURCE: &str = "hydra-tahoe-base";

#[derive(Default)]
struct Options<'a> {
    xcode: bool,
    license: Option<&'a str>,
    rust: bool,
}

impl<'a> Options<'a> {
    fn parse(args: &'a [String]) -> Result<Self> {
        let mut options = Self::default();
        let mut iter = args.iter().map(String::as_str);
        while let Some(arg) = iter.next() {
            match arg {
                "--xcode" => options.xcode = true,
                "--rust" => options.rust = true,
                "--accept-license" => {
                    options.license = Some(
                        iter.next()
                            .filter(|id| !id.starts_with('-'))
                            .context("Missing license ID")?,
                    )
                }
                _ => {
                    options.license = Some(arg.strip_prefix("--accept-license=").context(
                        "Usage: hydra tart-setup [--xcode --accept-license=ID] [--rust]",
                    )?)
                }
            }
        }
        Ok(options)
    }
}

fn host(cmd: &mut Command) -> Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("Launch {:?}", cmd.get_program()))?;
    ensure!(
        out.status.success(),
        "{:?} failed: {}",
        cmd.get_program(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

fn authorize(app: &Path, license: &str, accepted: Option<&str>) -> Result<()> {
    ensure!(
        license
            .strip_prefix("EA")
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())),
        "Unexpected Xcode license ID"
    );
    let terms = app.join("Contents/Resources/en.lproj/License.pdf");
    ensure!(
        accepted == Some(license),
        "Review {} and authorize the guest with --accept-license={license}",
        terms.display()
    );
    Ok(())
}

fn xcode(accepted: Option<&str>) -> Result<(PathBuf, String, String)> {
    let selected = PathBuf::from(host(Command::new("/usr/bin/xcode-select").arg("-p"))?);
    let app = selected
        .ancestors()
        .nth(2)
        .filter(|p| p.extension().is_some_and(|ext| ext == "app"))
        .context("Select an Xcode application with xcode-select")?;
    let read = |key: &str, path: &str| {
        host(
            Command::new("/usr/bin/plutil")
                .args(["-extract", key, "raw"])
                .arg(app.join(path)),
        )
    };
    let license = read("licenseID", "Contents/Resources/LicenseInfo.plist")?;
    authorize(app, &license, accepted)?;
    let version = read("CFBundleShortVersionString", "Contents/Info.plist")?;
    ensure!(tart::version(&version).is_some(), "Invalid Xcode version");
    Ok((app.to_owned(), license, version))
}

fn rust(home: &Path) -> Result<PathBuf> {
    let root = PathBuf::from(host(
        Command::new(home.join(".cargo/bin/rustup"))
            .args(["run", "stable", "rustc", "--print", "sysroot"]),
    )?);
    for target in ["aarch64-apple-ios", "aarch64-apple-ios-sim"] {
        ensure!(
            root.join("lib/rustlib").join(target).is_dir(),
            "Install {target} with rustup target add --toolchain stable {target}"
        );
    }
    Ok(root)
}

fn install_tart(root: &Path) -> Result<PathBuf> {
    let archive = root.join("tart.tar.gz");
    if !archive.exists() {
        let temp = tempfile::tempdir_in(root)?;
        let download = temp.path().join("tart.tar.gz");
        host(
            Command::new("gh")
                .args([
                    "release",
                    "download",
                    VERSION,
                    "-R",
                    "cirruslabs/tart",
                    "-p",
                    "tart.tar.gz",
                    "-O",
                ])
                .arg(&download),
        )?;
        fs::rename(download, &archive)?;
    }
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(&archive)?, &mut hash)?;
    ensure!(
        hex::encode(hash.finalize()) == SHA256,
        "Tart archive checksum mismatch"
    );
    let binary = root.join("tart.app/Contents/MacOS/tart");
    if !binary.exists() {
        host(
            Command::new("/usr/bin/tar")
                .arg("-xf")
                .arg(archive)
                .arg("-C")
                .arg(root),
        )?;
    }
    host(
        Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(root.join("tart.app")),
    )?;
    ensure!(
        host(Command::new(&binary).arg("--version"))? == VERSION,
        "Unexpected Tart version"
    );
    Ok(binary)
}

fn provision(cfg: &Value, stage: &Path, install: Option<String>, verify: String) -> Result<()> {
    if !tart::call(cfg, &["list", "--source", "local", "--quiet"])?
        .lines()
        .any(|s| s == SOURCE)
    {
        ensure!(
            tart::binary(cfg)?
                .args(["clone", IMAGE, SOURCE, "--concurrency", "2"])
                .status()?
                .success(),
            "Failed to fetch pinned macOS image"
        );
    }
    let base = cfg["tart"]["base"].as_str().context("Missing Tart base")?;
    tart::call(cfg, &["clone", SOURCE, base])?;
    let result = (|| {
        if let Some(script) = install {
            tart::install(cfg, stage, script)?;
        }
        tart::smoke(cfg, &stage.join("verify"), verify)
    })();
    if let Err(error) = result {
        tart::call(cfg, &["delete", base])
            .with_context(|| format!("{error}. Failed to remove incomplete base {base}"))?;
        return Err(error);
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    let options = Options::parse(args)?;
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        bail!("Tart requires Apple Silicon")
    }
    let home = std::env::home_dir().context("Missing home directory")?;
    let root = home.join(".local/share/hydra/tart");
    let cache = root.join("cache");
    let xcode = options.xcode.then(|| xcode(options.license)).transpose()?;
    let rust = options.rust.then(|| rust(&home)).transpose()?;
    let mut dirs = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dirs.mode(0o700);
    }
    dirs.recursive(true).create(&cache)?;
    let binary = install_tart(&root)?;
    let base = format!("hb-{}", hex::encode(rand::random::<[u8; 5]>()));
    let mut cfg = json!({"root":root,"tart":{"binary":binary,"base":base,"home":cache}});
    let stage = tempfile::Builder::new()
        .prefix("stage-")
        .tempdir_in(&root)?;
    let pack = |name: &str, dir: &Path, files: &[&str]| {
        host(
            Command::new("/usr/bin/tar")
                .args(["--no-xattrs", "--no-mac-metadata", "-cf"])
                .arg(stage.path().join(format!("{name}.tar")))
                .arg("-C")
                .arg(dir)
                .args(files),
        )
    };
    let mut install = String::from("cd \"/Volumes/My Shared Files/tools\"\n");
    let mut verify = String::from("sw_vers\n");
    if let Some((app, license, version)) = xcode {
        cfg["tart"]["xcode"] = json!(version);
        pack("xcode", &app, &["."])?;
        install.push_str(&format!(r#"sudo -n mkdir /Applications/Xcode.app
sudo -n tar -xf xcode.tar -C /Applications/Xcode.app
test "$(plutil -extract licenseID raw /Applications/Xcode.app/Contents/Resources/LicenseInfo.plist)" = '{license}'
sudo -n xcode-select -s /Applications/Xcode.app/Contents/Developer
sudo -n xcodebuild -license accept
sudo -n xcodebuild -runFirstLaunch
"#));
        verify.push_str("xcodebuild -version\nxcrun --sdk iphoneos --show-sdk-version\nxcrun --sdk iphonesimulator --show-sdk-version\n");
    }
    if let Some(sysroot) = rust {
        pack("rust", &sysroot, &["bin", "lib"])?;
        install.push_str(
            r#"sudo -n mkdir -p /opt/hydra/rust
sudo -n tar -xf rust.tar -C /opt/hydra/rust
lib=/opt/hydra/rust/lib
hostlib=$lib/rustlib/aarch64-apple-darwin/lib
if test -f "$lib/libLLVM.dylib" && ! test -e "$hostlib/libLLVM.dylib"; then
  sudo -n ln -s ../../../libLLVM.dylib "$hostlib/libLLVM.dylib"
fi
"#,
        );
        // Only public crates.io cache and index, never credentials or private sources.
        let registry = home.join(".cargo/registry");
        for kind in ["cache", "index"] {
            let dir = format!("{kind}/index.crates.io-1949cf8c6b5b557f");
            if registry.join(&dir).is_dir() {
                pack(kind, &registry, &[&dir])?;
                install.push_str(&format!("mkdir -p \"$HOME/.cargo/registry\"\ntar -xf {kind}.tar -C \"$HOME/.cargo/registry\"\n"));
            }
        }
        verify.push_str("rustc --version\ncargo --version\n/opt/hydra/rust/lib/rustlib/aarch64-apple-darwin/bin/rust-objcopy --version\n");
    }
    install.push_str("sync\n");
    provision(
        &cfg,
        stage.path(),
        (options.xcode || options.rust).then_some(install),
        verify,
    )?;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({"tart":cfg["tart"]}))?
    );
    Ok(())
}

#[cfg(test)]
mod tests;
