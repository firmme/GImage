#[cfg(not(target_os = "macos"))]
use base64::{Engine as _, engine::general_purpose::STANDARD};
use semver::Version;
use serde::Deserialize;
#[cfg(not(target_os = "macos"))]
use std::path::Path;
#[cfg(not(target_os = "macos"))]
use std::path::PathBuf;
#[cfg(not(target_os = "macos"))]
use std::process::{Command, Stdio};
use tempfile::TempDir;

const MAX_UPDATE_SIZE: u64 = 100 * 1024 * 1024;

#[derive(Debug)]
pub struct Update {
    pub version: Version,
    url: String,
    size: u64,
    sha256: String,
}

#[derive(Debug)]
pub struct StagedUpdate {
    directory: TempDir,
    #[cfg(not(target_os = "macos"))]
    executable: PathBuf,
    sha256: String,
}

#[cfg(target_os = "macos")]
#[path = "updater_macos.rs"]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{apply_from_args, available, check, download};

#[cfg(not(target_os = "macos"))]
pub fn available() -> bool {
    cfg!(all(windows, target_arch = "x86_64"))
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

#[cfg(not(target_os = "macos"))]
fn powershell_runtime_dir() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        let mut buf = vec![0u16; 260];
        let len = unsafe {
            windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(
                buf.as_mut_ptr(),
                buf.len() as u32,
            )
        } as usize;
        if len > 0 && len < buf.len() {
            let sys32 = PathBuf::from(OsString::from_wide(&buf[..len]));
            return Ok(sys32.join("WindowsPowerShell/v1.0"));
        }
    }
    let system = std::env::var_os("SystemRoot").ok_or("找不到 Windows 系统目录")?;
    Ok(Path::new(&system).join("System32/WindowsPowerShell/v1.0"))
}

#[cfg(not(target_os = "macos"))]
fn current_process_start_filetime() -> Option<u64> {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let mut created = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut exit = created;
        let mut kernel = created;
        let mut user = created;
        if GetProcessTimes(GetCurrentProcess(), &mut created, &mut exit, &mut kernel, &mut user) != 0 {
            return Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime));
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn powershell(script: &str) -> Result<Command, String> {
    if !cfg!(all(windows, target_arch = "x86_64")) {
        return Err("自动更新仅支持 Windows x64".into());
    }
    let runtime = powershell_runtime_dir()?;
    let mut command = Command::new(runtime.join("powershell.exe"));
    command.env("PSModulePath", runtime.join("Modules"));
    let bytes: Vec<_> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &STANDARD.encode(bytes),
        ])
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    Ok(command)
}

pub(super) fn release_from_json(
    json: &[u8],
    repo: &str,
    installed: &Version,
) -> Result<Option<Update>, String> {
    release_for_platform(json, repo, installed, asset_suffix())
}

pub(super) fn asset_suffix() -> &'static str {
    #[cfg(target_os = "macos")]
    let suffix = if cfg!(target_arch = "aarch64") { "macos-arm64.zip" } else { "macos-x86_64.zip" };
    #[cfg(not(target_os = "macos"))]
    let suffix = "win64.zip";
    suffix
}

fn release_for_platform(
    json: &[u8], repo: &str, installed: &Version, suffix: &str,
) -> Result<Option<Update>, String> {
    let release: Release =
        serde_json::from_slice(json).map_err(|_| "GitHub 返回的版本信息无法读取")?;
    let version = Version::parse(
        release
            .tag_name
            .strip_prefix('v')
            .ok_or("Release 标签格式不正确")?,
    )
    .map_err(|_| "Release 标签格式不正确")?;
    if release.draft
        || release.prerelease
        || !version.pre.is_empty()
        || !version.build.is_empty()
        || version <= *installed
    {
        return Ok(None);
    }
    let expected = format!("GImage-{version}-{suffix}");
    let url = format!(
        "https://github.com/{repo}/releases/download/{}/{expected}",
        release.tag_name
    );
    let asset = release
        .assets
        .into_iter()
        .find(|asset| asset.name == expected && asset.browser_download_url == url)
        .ok_or("新版尚未提供适用于此平台的更新文件")?;
    let digest = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or("新版缺少有效的 SHA-256 校验码")?;
    if asset.size == 0 || asset.size > MAX_UPDATE_SIZE {
        return Err("新版更新文件的大小不符合预期".into());
    }
    Ok(Some(Update {
        version,
        url,
        size: asset.size,
        sha256: digest.to_ascii_lowercase(),
    }))
}

#[cfg(not(target_os = "macos"))]
pub fn check() -> Result<Option<Update>, String> {
    let repo = env!("CARGO_PKG_REPOSITORY")
        .strip_prefix("https://github.com/")
        .ok_or("程序未配置 GitHub 发布仓库")?;
    let installed = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| "当前版本号无法识别")?;
    let output = powershell(concat!(
        include_str!("../../scripts/update-http.ps1"),
        r#"
        $ErrorActionPreference = 'Stop'
        [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
        $response = Open-UpdateResponse $env:GIMAGE_UPDATE_API 20000
        try {
            $stream = $response.GetResponseStream()
            $memory = [IO.MemoryStream]::new()
            try {
                $buffer = [byte[]]::new(16384)
                $limit = 2 * 1024 * 1024
                while (($count = $stream.Read($buffer, 0, $buffer.Length)) -gt 0) {
                    if ($memory.Length + $count -gt $limit) {
                        throw 'GitHub release response exceeded size limit.'
                    }
                    $memory.Write($buffer, 0, $count)
                }
                [Console]::Write([Text.Encoding]::UTF8.GetString($memory.ToArray()))
            } finally { $memory.Dispose() }
        } finally { $response.Dispose() }
    "#
    ))?
    .env(
        "GIMAGE_UPDATE_API",
        format!("https://api.github.com/repos/{repo}/releases/latest"),
    )
    .output()
    .map_err(|error| format!("无法启动更新检查：{error}"))?;
    if !output.status.success() {
        tracing::warn!(error = %String::from_utf8_lossy(&output.stderr), "GitHub update request failed");
        return Err("无法读取 GitHub Release，请检查网络连接后重试".into());
    }
    release_from_json(&output.stdout, repo, &installed)
}

#[cfg(not(target_os = "macos"))]
pub fn download(update: Update) -> Result<StagedUpdate, String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let parent = executable.parent().ok_or("找不到程序目录")?;
    let directory = tempfile::Builder::new()
        .prefix(".gimage-update-")
        .tempdir_in(parent)
        .map_err(|error| format!("程序目录不可写：{error}"))?;
    let entry = format!("GImage-{}-win64/gimage.exe", update.version);
    let output = powershell(concat!(
        include_str!("../../scripts/update-http.ps1"),
        include_str!("../../scripts/update-sha256.ps1"),
        include_str!("../../scripts/update-zip.ps1"),
        include_str!("../../scripts/stage-update.ps1"),
    ))?
    .env("GIMAGE_UPDATE_URL", update.url)
    .env("GIMAGE_UPDATE_DIRECTORY", directory.path())
    .env("GIMAGE_UPDATE_ENTRY", entry)
    .env("GIMAGE_UPDATE_SIZE", update.size.to_string())
    .env("GIMAGE_UPDATE_SHA256", &update.sha256)
    .output()
    .map_err(|error| format!("无法启动更新下载：{error}"))?;
    if !output.status.success() {
        tracing::warn!(error = %String::from_utf8_lossy(&output.stderr), "Windows update staging failed");
        return Err(match output.status.code() {
            Some(11) => "更新包下载失败或超时，请重试或从 GitHub 下载 Windows ZIP。",
            Some(12) => "更新包 SHA-256 校验失败，未替换当前版本。",
            Some(13) => "无法从更新包提取有效的 Windows 程序，未替换当前版本。",
            _ => "无法准备 Windows 更新，未替换当前版本。",
        }.into());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let sha256 = stdout.trim();
    if sha256.len() != 64 || !sha256.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("无法校验提取后的 Windows 程序，未替换当前版本。".into());
    }
    Ok(StagedUpdate {
        directory,
        executable,
        sha256: sha256.to_ascii_lowercase(),
    })
}

#[cfg(not(target_os = "macos"))]
impl StagedUpdate {
    pub fn launch(self) -> Result<(), String> {
        let mut command = powershell(concat!(
            include_str!("../../scripts/update-sha256.ps1"),
            include_str!("../../scripts/apply-update.ps1")
        ))?;
        command
            .env("GIMAGE_UPDATE_PARENT", std::process::id().to_string())
            .env("GIMAGE_UPDATE_DIRECTORY", self.directory.path())
            .env("GIMAGE_UPDATE_TARGET", &self.executable)
            .env("GIMAGE_UPDATE_SHA256", &self.sha256)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(start_ft) = current_process_start_filetime() {
            command.env("GIMAGE_UPDATE_PARENT_START", start_ft.to_string());
        }
        command
            .spawn()
            .map_err(|error| format!("无法启动更新程序：{error}"))?;
        let _ = self.directory.keep();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_newer_release_and_exact_verified_asset() {
        let installed = Version::parse("0.1.1").unwrap();
        let repo = "firmme/GImage";
        let asset =
            format!("https://github.com/{repo}/releases/download/v0.1.2/GImage-0.1.2-win64.zip");
        let mut release = serde_json::json!({
            "tag_name": "v0.1.2", "draft": false, "prerelease": false,
            "assets": [{
                "name": "GImage-0.1.2-win64.zip", "browser_download_url": asset, "size": 48_000_000,
                "digest": format!("sha256:{}", "a".repeat(64))
            }]
        });
        let parse = |json: &serde_json::Value| {
            release_for_platform(&serde_json::to_vec(json).unwrap(), repo, &installed, "win64.zip")
        };
        assert_eq!(
            parse(&release).unwrap().unwrap().version,
            Version::parse("0.1.2").unwrap()
        );
        release["assets"][0]["browser_download_url"] =
            "https://example.org/GImage-0.1.2-win64.zip".into();
        assert!(parse(&release).is_err());
        release["assets"][0]["browser_download_url"] = asset.into();
        release["assets"][0]["digest"] = serde_json::Value::Null;
        assert!(parse(&release).is_err());
        release["tag_name"] = "v0.1.1".into();
        assert!(parse(&release).unwrap().is_none());
    }
    #[cfg(windows)]
    #[test]
    fn windows_selects_zip_even_when_legacy_exe_is_also_present() {
        let repo = "firmme/GImage";
        let installed = Version::new(0, 3, 15);
        let asset = |suffix| serde_json::json!({
            "name": format!("GImage-0.3.16-{suffix}"),
            "browser_download_url": format!("https://github.com/{repo}/releases/download/v0.3.16/GImage-0.3.16-{suffix}"),
            "size": 1000,
            "digest": format!("sha256:{}", "b".repeat(64)),
        });
        let exe = asset("win64.exe");
        let zip = asset("win64.zip");
        let mut release = serde_json::json!({
            "tag_name": "v0.3.16", "draft": false, "prerelease": false,
            "assets": [exe.clone(), zip],
        });
        let parse = |release: &serde_json::Value| {
            release_from_json(&serde_json::to_vec(release).unwrap(), repo, &installed)
        };
        assert!(parse(&release).unwrap().unwrap().url.ends_with("-win64.zip"));
        release["assets"] = serde_json::json!([exe]);
        assert!(parse(&release).is_err());
    }

}
