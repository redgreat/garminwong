//! 检查 GitHub Release 更新。
//!
//! 只负责「有没有新版、新版在哪」，不自动下载安装：桌面端是 ad-hoc 签名 +
//! 未公证的 .app / .exe，静默替换二进制在 macOS 上会被 Gatekeeper 拦下来，
//! 让用户点开下载页自己装，比在后台换文件靠谱得多。
//!
//! **为什么不直接调 `api.github.com/repos/.../releases/latest`**：
//! 未认证的 API 只有每小时 60 次配额，同一个出口 IP 下很容易撞上 403
//! （用户报过「检查更新失败：GitHub 返回 403」）。改成请求
//! `/releases/latest` 这个**网页**地址，靠 302 跳转到 `/releases/tag/vX.Y.Z`，
//! 从最终 URL 里取版本号 —— 走的是网页路径，没有那个配额限制。

use serde::Deserialize;

const RELEASES_PAGE: &str = "https://github.com/redgreat/garminwong/releases/latest";
const API_LATEST: &str = "https://api.github.com/repos/redgreat/garminwong/releases/latest";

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

/// GitHub `/releases/latest` 的返回里只关心这几个字段（API 兜底路径用）。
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

fn http_client(current: &str) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(format!("garminwong/{current}"))
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {e}"))
}

/// 查询最新版本。返回 `Ok(None)` 表示已经是最新（或版本号无法比较）。
pub async fn check(current: &str) -> Result<Option<UpdateInfo>, String> {
    let client = http_client(current)?;

    // ① 网页重定向：https://github.com/<repo>/releases/latest
    //    → 302 → https://github.com/<repo>/releases/tag/vX.Y.Z
    //    走网页，没有 API 的每小时配额限制。
    match latest_via_redirect(&client).await {
        Ok(Some((version, url))) => {
            if !is_newer(&version, current) {
                return Ok(None);
            }
            return Ok(Some(UpdateInfo { version, url }));
        }
        // 明确「已经是最新」和「拿不到」要分开：拿不到才去试 API
        Ok(None) => return Ok(None),
        Err(_) => {}
    }

    // ② API 兜底（比如某些网络环境下 github.com 被拦但 api.github.com 通）
    latest_via_api(&client, current).await
}

/// 跟随 `/releases/latest` 的重定向，从最终 URL 里取 tag。
async fn latest_via_redirect(client: &reqwest::Client) -> Result<Option<(String, String)>, String> {
    let resp = client
        .get(RELEASES_PAGE)
        .send()
        .await
        .map_err(|e| format!("请求 GitHub 失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub 返回 {}", resp.status().as_u16()));
    }
    let final_url = resp.url().to_string();
    // 期望形如 .../releases/tag/v0.2.6
    let Some(tag) = final_url.rsplit('/').next() else {
        return Err("无法从跳转地址里解析版本号".to_string());
    };
    if !tag.starts_with('v') && !tag.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        // 跳转到了别处（比如仓库不存在时落到 404 页），别把路径片段当版本号
        return Err(format!("跳转地址里没有版本号: {final_url}"));
    }
    let version = tag.trim_start_matches('v').to_string();
    Ok(Some((version, final_url)))
}

/// API 兜底：`/releases/latest` 的 JSON。
async fn latest_via_api(
    client: &reqwest::Client,
    current: &str,
) -> Result<Option<UpdateInfo>, String> {
    let resp = client
        .get(API_LATEST)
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
    fn newer_detection() {
        assert!(is_newer("0.2.6", "0.2.5"));
        assert!(is_newer("0.3.0", "0.2.9"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(!is_newer("0.2.5", "0.2.5"));
        assert!(!is_newer("0.2.4", "0.2.5"));
        // 带前缀也能比
        assert!(is_newer("v0.2.6", "0.2.5"));
    }

    #[test]
    fn version_parse_handles_prefix_and_suffix() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("v0.2.6-beta.1"), Some((0, 2, 6)));
        assert_eq!(parse_version("2.0.0+build5"), Some((2, 0, 0)));
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("abc"), None);
    }

    #[test]
    fn tag_from_redirect_url() {
        // 从跳转后的地址里取版本号：只认 `/releases/tag/` 后面的那一段
        let url = "https://github.com/redgreat/garminwong/releases/tag/v0.2.6";
        let tag = url.rsplit('/').next().unwrap();
        assert_eq!(tag, "v0.2.6");
        assert_eq!(tag.trim_start_matches('v'), "0.2.6");
    }

    #[test]
    fn latest_release_page_is_not_the_api() {
        // 主路径必须走网页（没配额），API 只作兜底
        assert!(!RELEASES_PAGE.contains("api.github.com"));
        assert!(API_LATEST.contains("api.github.com"));
    }
}
