//! 检查 GitHub Release 更新。
//!
//! 只负责「有没有新版、新版在哪」，不自动下载安装：桌面端是 ad-hoc 签名 +
//! 未公证的 .app / .exe，静默替换二进制在 macOS 上会被 Gatekeeper 拦下来，
//! 让用户点开下载页自己装，比在后台换文件靠谱得多。

use serde::Deserialize;

const LATEST_RELEASE: &str = "https://api.github.com/repos/redgreat/garminwong/releases/latest";
const RELEASES_PAGE: &str = "https://github.com/redgreat/garminwong/releases/latest";

/// 打开下载页用的地址（找不到具体版本时也能用）。
pub fn releases_url() -> &'static str {
    RELEASES_PAGE
}

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    /// 新版本号（去掉前缀 `v`）
    pub version: String,
    /// 下载页地址
    pub url: String,
}

/// GitHub `/releases/latest` 的返回里只关心这几个字段。
#[derive(Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
}

/// 把 `v1.2.3` / `1.2.3` / `1.2` 解析成可比较的三段数字。
fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let core = text.trim().trim_start_matches('v').trim_start_matches('V');
    // 去掉预发布 / 构建元数据后缀
    let core = core.split(['-', '+']).next().unwrap_or(core);
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        // 解析不了就退回字符串比较：至少「不一样」时提示一次，不会漏掉发版
        _ => latest.trim().trim_start_matches('v') != current.trim().trim_start_matches('v'),
    }
}

/// 查询最新版本。返回 `Ok(None)` 表示已经是最新（或版本号无法比较）。
pub async fn check(current: &str) -> Result<Option<UpdateInfo>, String> {
    let client = reqwest::Client::builder()
        .user_agent(format!("garminwong/{}", current))
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {e}"))?;
    let resp = client
        .get(LATEST_RELEASE)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("请求 GitHub 失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub 返回 {}", resp.status().as_u16()));
    }
    let release: Release = resp
        .json()
        .await
        .map_err(|e| format!("解析发布信息失败: {e}"))?;
    if !is_newer(&release.tag_name, current) {
        return Ok(None);
    }
    Ok(Some(UpdateInfo {
        version: release.tag_name.trim_start_matches('v').to_string(),
        url: release.html_url,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parse_handles_prefix_and_suffix() {
        assert_eq!(parse_version("v0.2.0"), Some((0, 2, 0)));
        assert_eq!(parse_version("1.2.3-beta.1"), Some((1, 2, 3)));
        assert_eq!(parse_version("0.2"), Some((0, 2, 0)));
        assert_eq!(parse_version("release"), None);
    }

    #[test]
    fn newer_detection() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.1.0", "0.2.0"));
    }
}
