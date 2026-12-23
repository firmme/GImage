use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use semver::Version;

use super::{StagedUpdate, Update};

fn bundle_path() -> Result<PathBuf, String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let bundle = executable.ancestors().nth(3).ok_or("找不到应用包")?;
    if bundle.extension().is_some_and(|ext| ext == "app")
        && executable == bundle.join("Contents/MacOS/gimage")
    {
        Ok(bundle.to_owned())
    } else {
        Err("应用内更新需要从 GImage.app 启动。".into())
    }
}

pub fn available() -> bool {
    bundle_path().is_ok()
}

fn curl(seconds: &str, max_size: u64) -> Command {
    let mut command = Command::new("/usr/bin/curl");
    command
        .args([
            "--disable",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-redirs",
            "4",
            "--connect-timeout",
            "15",
            "--max-time",
            seconds,
            "--max-filesize",
        ])
        .arg(max_size.to_string());
    command
}

pub fn check() -> Result<Option<Update>, String> {
    let repo = env!("CARGO_PKG_REPOSITORY")
        .strip_prefix("https://github.com/")
        .ok_or("程序未配置 GitHub 发布仓库")?;
    let installed = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|error| error.to_string())?;
    let output = curl("20", 2 * 1024 * 1024)
        .arg(format!(
            "https://api.github.com/repos/{repo}/releases/latest"
        ))
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("无法读取 GitHub Release，请检查网络连接后重试".into());
    }
    super::release_from_json(&output.stdout, repo, &installed)
}

fn verified_app(path: &Path) -> Result<(), String> {
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return Err("更新包中缺少 GImage.app".into());
    }
    let output = Command::new("/usr/bin/codesign")
        .args([
            "--verify",
            "--deep",
            "--strict",
            "-R",
            "=identifier \"com.firmme.gimage\"",
        ])
        .arg(path)
        .output()
        .map_err(|error| error.to_string())?;
    output
        .status
        .success()
        .then_some(())
        .ok_or_else(|| "新版应用的签名无效".into())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let output = Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(path)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("无法计算文件 SHA-256 校验码".into());
    }
    let hex = output
        .stdout
        .split(|byte| byte.is_ascii_whitespace())
        .next()
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("SHA-256 输出格式无效")?;
    Ok(hex.to_ascii_lowercase())
}

fn validate_zip_entries(archive: &Path) -> Result<(), String> {
    let output = Command::new("/usr/bin/zipinfo")
        .arg("-1")
        .arg(archive)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("无法读取更新包目录列表".into());
    }
    let listing = String::from_utf8(output.stdout).map_err(|_| "更新包文件名编码无效")?;
    let mut has_binary = false;
    for entry in listing.lines().filter(|line| !line.is_empty()) {
        if entry.starts_with('/')
            || entry.contains('\\')
            || Path::new(entry)
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir))
            || !(entry == "GImage.app" || entry == "GImage.app/" || entry.starts_with("GImage.app/"))
        {
            return Err("更新包含非法路径，已拒绝解压".into());
        }
        if entry == "GImage.app/Contents/MacOS/gimage" {
            has_binary = true;
        }
    }
    if !has_binary {
        return Err("更新包中缺少 GImage.app 主程序".into());
    }
    Ok(())
}

pub fn download(update: Update) -> Result<StagedUpdate, String> {
    use std::os::unix::fs::PermissionsExt;
    let bundle = bundle_path()?;
    let parent = bundle.parent().ok_or("找不到应用所在目录")?;
    let directory = tempfile::Builder::new()
        .prefix(".gimage-update-")
        .tempdir_in(parent)
        .map_err(|error| format!("应用所在目录不可写：{error}"))?;
    let _ = std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700));
    let archive = directory.path().join("update.zip");
    let status = curl("90", update.size)
        .arg("--output")
        .arg(&archive)
        .arg(update.url)
        .status()
        .map_err(|error| error.to_string())?;
    if !status.success()
        || archive.metadata().map_err(|error| error.to_string())?.len() != update.size
    {
        return Err("更新下载失败或文件大小不符".into());
    }
    if sha256_file(&archive)? != update.sha256 {
        return Err("更新 SHA-256 校验失败".into());
    }
    validate_zip_entries(&archive)?;
    let unpack = directory.path().join("unpacked");
    let status = Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(&archive)
        .arg(&unpack)
        .status()
        .map_err(|error| error.to_string())?;
    if !status.success() {
        return Err("无法解压更新包".into());
    }
    let replacement = unpack.join("GImage.app");
    verified_app(&replacement)?;
    let plist = replacement.join("Contents/Info.plist");
    let version = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", "Print CFBundleShortVersionString"])
        .arg(plist)
        .output()
        .map_err(|error| error.to_string())?;
    if !version.status.success()
        || String::from_utf8_lossy(&version.stdout).trim() != update.version.to_string()
    {
        return Err("更新包版本与发布版本不符".into());
    }
    let binary_sha256 = sha256_file(&replacement.join("Contents/MacOS/gimage"))?;
    Ok(StagedUpdate { directory, sha256: binary_sha256 })
}

impl StagedUpdate {
    pub fn launch(self) -> Result<(), String> {
        Command::new(std::env::current_exe().map_err(|error| error.to_string())?)
            .arg("--gimage-apply-update")
            .arg(std::process::id().to_string())
            .arg(self.directory.path())
            .arg(&self.sha256)
            .stdin(Stdio::null())
            .spawn()
            .map_err(|error| format!("无法启动更新程序：{error}"))?;
        let _ = self.directory.keep();
        Ok(())
    }
}

pub fn apply_from_args() -> Option<Result<(), String>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--gimage-apply-update")) {
        return None;
    }
    let result = (|| {
        let pid = args
            .next()
            .and_then(|arg| arg.to_str()?.parse::<libc::pid_t>().ok())
            .filter(|pid| *pid > 1)
            .ok_or("无效的应用进程")?;
        let stage = PathBuf::from(args.next().ok_or("缺少更新目录")?);
        let expected_sha256 = args
            .next()
            .and_then(|arg| arg.into_string().ok())
            .filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("缺少有效的更新校验码")?
            .to_ascii_lowercase();
        apply(pid, &stage, &expected_sha256)
    })();
    Some(result)
}

fn swap(first: &Path, second: &Path) -> Result<(), String> {
    let first = CString::new(first.as_os_str().as_bytes()).map_err(|error| error.to_string())?;
    let second = CString::new(second.as_os_str().as_bytes()).map_err(|error| error.to_string())?;
    // Both adjacent bundle paths are valid NUL-terminated strings for the call.
    if unsafe { libc::renamex_np(first.as_ptr(), second.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

fn apply(pid: libc::pid_t, stage: &Path, expected_sha256: &str) -> Result<(), String> {
    let bundle = bundle_path()?;
    let unpack = stage.join("unpacked");
    if stage.parent() != bundle.parent()
        || !stage
            .file_name()
            .is_some_and(|name| name.as_bytes().starts_with(b".gimage-update-"))
        || !stage.symlink_metadata().is_ok_and(|meta| meta.is_dir())
        || !unpack.symlink_metadata().is_ok_and(|meta| meta.is_dir())
    {
        return Err("无效的更新目录".into());
    }
    let replacement = unpack.join("GImage.app");
    let deadline = Instant::now() + Duration::from_secs(20);
    // Signal zero queries existence without interrupting the app.
    while unsafe { libc::kill(pid, 0) } == 0 {
        if Instant::now() >= deadline {
            return Err("应用未退出，更新已取消".into());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    // Re-verify bundle structure, code signature, and binary SHA-256 right before swap
    // to eliminate the TOCTOU window while waiting for the parent process to exit.
    if !stage.symlink_metadata().is_ok_and(|meta| meta.is_dir())
        || !unpack.symlink_metadata().is_ok_and(|meta| meta.is_dir())
    {
        return Err("无效的更新目录".into());
    }
    verified_app(&replacement)?;
    if sha256_file(&replacement.join("Contents/MacOS/gimage"))? != expected_sha256 {
        return Err("更新程序 SHA-256 复验失败".into());
    }
    swap(&bundle, &replacement)?;
    let launched = Command::new("/usr/bin/open")
        .arg("-n")
        .arg(&bundle)
        .status()
        .is_ok_and(|status| status.success());
    if !launched {
        swap(&bundle, &replacement)?;
        let _ = Command::new("/usr/bin/open").arg("-n").arg(&bundle).status();
    }
    std::fs::remove_dir_all(stage).map_err(|error| error.to_string())?;
    launched
        .then_some(())
        .ok_or_else(|| "新版无法启动，已还原旧版".into())
}
