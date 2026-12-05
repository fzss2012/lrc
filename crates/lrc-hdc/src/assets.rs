//! hosScrcpy 组件资源（server .so / uitest agent .so）的定位、提取与 md5 校验。
//!
//! 合规（规范 §10）：Huawei hosScrcpy jar 与 hdc 二进制不在 Apache-2.0 范围内，
//! 仓库不提交这些二进制；运行时从本机已安装的 DevEco Testing 插件 / 用户配置的 jar
//! 提取到缓存目录（%LOCALAPPDATA%/lrc/hdc-assets），只在内存/磁盘本地使用。

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};

use crate::error::{ErrorCode, HdcError, HdcResult};
use crate::version::{AgentVariant, VariantFamily};

/// 设备端投屏 server 的固定落地路径（规范 §3.2 第 4 条）。
pub const DEVICE_SERVER_PATH: &str = "/data/local/tmp/libscreen_casting.z.so";
/// 设备端 uitest agent 的落地路径（jar 反编译确认：/data/local/tmp/agent.so）。
pub const DEVICE_AGENT_PATH: &str = "/data/local/tmp/agent.so";
/// 设备端 extension-name 使用的文件名（= DEVICE_SERVER_PATH 的 basename）。
pub const DEFAULT_EXTENSION_NAME: &str = "libscreen_casting.z.so";

/// 一个可推送的 server/agent 组件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetFile {
    /// 资源文件名（如 libscrcpy_server_unix_6.5-20260313.z.so）。
    pub name: String,
    /// 本机绝对路径（已提取到缓存目录）。
    pub path: PathBuf,
    /// md5（小写十六进制，32 字符）。
    pub md5: String,
}

impl AssetFile {
    pub fn version(&self) -> Option<AssetVersion> {
        server_variant_of(&self.name).and_then(|v| match v {
            ServerKind::Unix(ver) | ServerKind::Legacy510(ver) => Some(ver),
            _ => None,
        })
    }
}

/// server 变体按文件名识别出的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ServerKind {
    /// ≥ 6.0.2.1：libscrcpy_server_unix_<版本>-<日期>.z.so
    Unix(AssetVersion),
    /// 5.1.1.2–5.1.1.3：libscrcpy_server_5.10-<日期>.z.so
    Legacy510(AssetVersion),
    /// < 5.1.1.2：libscrcpy_server1/2/3.z.so
    LegacyOne(u32),
    /// 模拟器/云手机
    Emulator,
}

/// 从文件名解析出的版本（server 变体用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetVersion {
    pub major: u32,
    pub minor: u32,
}

impl std::fmt::Display for AssetVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// 按文件名识别 server 变体。
pub fn server_variant_of(name: &str) -> Option<ServerKind> {
    let base = Path::new(name).file_name()?.to_string_lossy().into_owned();
    if !base.starts_with("libscrcpy_server") || !base.ends_with(".so") {
        return None;
    }
    if base.contains("emulator") {
        return Some(ServerKind::Emulator);
    }
    if let Some(rest) = base.strip_prefix("libscrcpy_server_unix_") {
        // 6.9-20260801.z.so → 6.9
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        return Some(ServerKind::Unix(parse_asset_version(&digits)?));
    }
    if base.contains("_5.10-") {
        return Some(ServerKind::Legacy510(AssetVersion {
            major: 5,
            minor: 10,
        }));
    }
    if let Some(rest) = base.strip_prefix("libscrcpy_server") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(rank) = digits.parse::<u32>() {
            return Some(ServerKind::LegacyOne(rank));
        }
    }
    None
}

fn parse_asset_version(text: &str) -> Option<AssetVersion> {
    let mut parts = text.trim_end_matches('.').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    Some(AssetVersion { major, minor })
}

/// 组件资源集合。
#[derive(Debug, Clone)]
pub struct HdcAssets {
    /// 组件来源（jar 路径或资源目录）。
    pub source: PathBuf,
    /// 已提取到本机的 server 变体。
    pub servers: Vec<AssetFile>,
    /// 已提取到本机的 agent 变体。
    pub agents: Vec<AssetFile>,
}

impl HdcAssets {
    /// 定位并提取组件。explicit 可以是 jar 文件或已解包资源目录。
    ///
    /// 查找顺序：显式路径 > LRC_HOS_SCRCPY_JAR / LRC_HOS_SCRCPY_DIR > 可执行文件同目录
    /// > DevEco Testing 插件目录 > 缓存目录。
    pub fn discover(explicit: Option<&Path>) -> HdcResult<Self> {
        if let Some(path) = explicit {
            return Self::from_path(path);
        }
        if let Some(dir) = env_path("LRC_HOS_SCRCPY_DIR") {
            return Self::from_path(&dir);
        }
        if let Some(jar) = env_path("LRC_HOS_SCRCPY_JAR") {
            return Self::from_path(&jar);
        }
        for candidate in discover_candidates() {
            if candidate.is_file() {
                return Self::from_path(&candidate);
            } else if candidate.is_dir() {
                // 目录可能是已解包的 .so，也可能是内置 jar 所在目录
                if let Some(jar) = find_jar_in(&candidate) {
                    return Self::from_jar(&jar);
                }
                if dir_has_assets(&candidate) {
                    return Self::from_dir(&candidate);
                }
            }
        }
        Err(HdcError::new(
            ErrorCode::Component,
            format!(
                 "未找到 hosScrcpy 组件：请设置 LRC_HOS_SCRCPY_JAR 指向 hosScrcpy*.jar，或把 server/agent .so 放到 {}（仅限个人研究，不得再分发）",
                cache_root().display()
            ),
        ))
    }

    fn from_path(path: &Path) -> HdcResult<Self> {
        if path.is_dir() {
            Self::from_dir(path)
        } else {
            Self::from_jar(path)
        }
    }

    fn from_dir(dir: &Path) -> HdcResult<Self> {
        let mut servers = Vec::new();
        let mut agents = Vec::new();
        let entries = fs::read_dir(dir).map_err(|e| {
            HdcError::new(ErrorCode::Component, format!("读取组件目录 {} 失败：{e}", dir.display()))
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if server_variant_of(&name).is_some() || is_agent_asset(&name) {
                let md5 = file_md5(&path)?;
                let file = AssetFile {
                    name: name.clone(),
                    path,
                    md5,
                };
                if is_agent_asset(&name) {
                    agents.push(file);
                } else {
                    servers.push(file);
                }
            }
        }
        Self::sort(servers, agents, dir.to_path_buf())
    }

    fn from_jar(jar: &Path) -> HdcResult<Self> {
        let jar_bytes = fs::metadata(jar).map(|m| (m.len(), m.modified().ok())).ok();
        let cache = cache_root().join(asset_cache_key(jar));
        let marker = cache.join(".source-meta");
        let meta = jar_bytes
            .map(|(len, modified)| {
                format!(
                    "{}|{:?}",
                    len,
                    modified.and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs())
                )
            })
            .unwrap_or_default();
        let cached_meta = fs::read_to_string(&marker).unwrap_or_default();
        if cached_meta.trim() == meta.trim() && cache.is_dir() {
            if let Ok(dir) = Self::from_dir(&cache) {
                if !dir.servers.is_empty() {
                    return Ok(HdcAssets {
                        source: jar.to_path_buf(),
                        ..dir
                    });
                }
            }
        }

        let file = fs::File::open(jar).map_err(|e| {
            HdcError::new(ErrorCode::Component, format!("打开组件 jar {} 失败：{e}", jar.display()))
        })?;
        let mut archive = zip::ZipArchive::new(file).map_err(|e| {
            HdcError::new(ErrorCode::Component, format!("解析组件 jar {} 失败：{e}", jar.display()))
        })?;
        fs::create_dir_all(&cache).map_err(|e| {
            HdcError::new(ErrorCode::Component, format!("创建组件缓存 {} 失败：{e}", cache.display()))
        })?;
        let mut extracted: Vec<PathBuf> = Vec::new();
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| {
                HdcError::new(ErrorCode::Component, format!("读取 jar 条目失败：{e}"))
            })?;
            if entry.is_dir() {
                continue;
            }
            let entry_name = match entry.name() {
                Ok(name) => name.to_string(),
                Err(_) => continue,
            };
            let Some(base) = Path::new(&entry_name)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
            else {
                continue;
            };
            if server_variant_of(&base).is_none() && !is_agent_asset(&base) {
                continue;
            }
            let target = cache.join(&base);
            let mut buf = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut buf).map_err(|e| {
                HdcError::new(ErrorCode::Component, format!("解压 jar 条目 {base} 失败：{e}"))
            })?;
            fs::write(&target, &buf).map_err(|e| {
                HdcError::new(
                    ErrorCode::Component,
                    format!("写入组件缓存 {} 失败：{e}", target.display()),
                )
            })?;
            extracted.push(target);
        }
        if extracted.is_empty() {
            return Err(HdcError::new(
                ErrorCode::Component,
                format!("组件 jar {} 里没有 server/agent .so", jar.display()),
            ));
        }
        let _ = fs::write(&marker, &meta);
        let mut assets = Self::from_dir(&cache)?;
        assets.source = jar.to_path_buf();
        Ok(assets)
    }

    fn sort(mut servers: Vec<AssetFile>, mut agents: Vec<AssetFile>, source: PathBuf) -> HdcResult<Self> {
        servers.sort_by(|a, b| {
            let ka = server_variant_of(&a.name);
            let kb = server_variant_of(&b.name);
            kb.cmp(&ka).then_with(|| b.name.cmp(&a.name))
        });
        agents.sort_by(|a, b| b.name.cmp(&a.name));
        if servers.is_empty() && agents.is_empty() {
            return Err(HdcError::new(
                ErrorCode::Component,
                format!("{} 里没有可用的 server/agent 组件（.so）", source.display()),
            ));
        }
        Ok(Self {
            source,
            servers,
            agents,
        })
    }

    /// 按兼容矩阵挑 server 候选（同族内新版本优先；调用方按顺序尝试）。
    pub fn server_candidates(&self, family: VariantFamily) -> Vec<&AssetFile> {
        self.servers
            .iter()
            .filter(|f| match (family, server_variant_of(&f.name)) {
                (VariantFamily::ServerUnix6, Some(ServerKind::Unix(_))) => true,
                (VariantFamily::ServerLegacy510, Some(ServerKind::Legacy510(_))) => true,
                (VariantFamily::ServerLegacy1, Some(ServerKind::LegacyOne(_))) => true,
                (VariantFamily::ServerEmulator, Some(ServerKind::Emulator)) => true,
                _ => false,
            })
            .collect()
    }

    /// 按 uitest 版本/CPU 架构挑 agent 变体（与 hosScrcpy 反编译逻辑一致）。
    pub fn agent_for(&self, variant: AgentVariant) -> HdcResult<&AssetFile> {
        let wanted = variant.file_name();
        self.agents
            .iter()
            .find(|f| f.name == wanted)
            .ok_or_else(|| {
                HdcError::new(
                    ErrorCode::Component,
                    format!(
                        "组件里没有 {wanted}（需要的 agent 版本 {}.{}.{}）",
                        variant.version().0,
                        variant.version().1,
                        variant.version().2
                    ),
                )
            })
    }

    /// 设备端 extension-name（server .so 的 basename）。
    pub fn device_extension_name(&self, server: &AssetFile) -> String {
        let _ = server;
        DEFAULT_EXTENSION_NAME.to_string()
    }
}

fn is_agent_asset(name: &str) -> bool {
    name.starts_with("uitest_agent") && name.ends_with(".so")
}

/// 组件缓存根目录：%LOCALAPPDATA%/lrc/hdc-assets（不可用时退回临时目录）。
pub fn cache_root() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);
    base.join("lrc").join("hdc-assets")
}

fn asset_cache_key(jar: &Path) -> String {
    let stem = jar
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "hosScrcpy".into());
    sanitize(&stem)
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' })
        .collect()
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

fn has_extension(name: &str, ext: &str) -> bool {
    name.to_ascii_lowercase().ends_with(ext)
}

fn find_jar_in(dir: &Path) -> Option<std::path::PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
            if has_extension(&name, ".jar") {
                return Some(path);
            }
        }
    }
    None
}

fn dir_has_assets(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if !path.is_file() {
            return false;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        name.ends_with(".so")
    })
}

/// 仓库/发行包内置组件：与 exe 同级的 hos-scrcpy/（jar）或 hdc-assets/（.so），
/// 以及源码树里沿 exe 目录向上 5 层的 tools/hos-scrcpy、tools/hdc-assets。
pub fn bundled_asset_candidates() -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(exe) = std::env::current_exe() else {
        return out;
    };
    let Some(exe_dir) = exe.parent() else {
        return out;
    };
    out.push(exe_dir.join("hos-scrcpy"));
    out.push(exe_dir.join("hdc-assets"));
    out.extend(bundled_asset_candidates_for(exe_dir));
    out
}

fn bundled_asset_candidates_for(exe_dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut dir = Some(exe_dir);
    for _ in 0..5 {
        let Some(current) = dir else {
            break;
        };
        out.push(current.join("tools").join("hos-scrcpy"));
        out.push(current.join("tools").join("hdc-assets"));
        out.push(current.join("tools").join("hos-scrcpy.jar"));
        dir = current.parent();
    }
    out
}

/// 本机常见的 hosScrcpy jar/资源位置（不含仓库；用户自行安装/放置）。
fn discover_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            out.push(dir.join("hosScrcpy.jar"));
            out.push(dir.join("lib").join("hosScrcpy.jar"));
            out.push(dir.join("hdc-assets"));
        }
    }
    out.extend(bundled_asset_candidates());
    out.push(cache_root());
    // DevEco Testing / Hypium 插件目录（IDE 自带组件）：
    // %LOCALAPPDATA%/JetBrains/<product>/plugins/DevecoTesting-Hypium/lib/*.jar
    for root in [
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        std::env::var_os("APPDATA").map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    {
        for ide in ["JetBrains", "Huawei"] {
            let base = root.join(ide);
            let Ok(entries) = fs::read_dir(&base) else {
                continue;
            };
            for product in entries.flatten().take(64) {
                let plugin = product.path().join("plugins").join("DevecoTesting-Hypium").join("lib");
                let Ok(files) = fs::read_dir(&plugin) else {
                    continue;
                };
                for f in files.flatten() {
                    let name = f.file_name().to_string_lossy().into_owned();
                    if name.starts_with("hosScrcpy") && name.ends_with(".jar") {
                        out.push(f.path());
                    }
                }
            }
        }
    }
    out
}

/// 计算文件 md5（小写十六进制）。
pub fn file_md5(path: &Path) -> HdcResult<String> {
    let mut file = fs::File::open(path).map_err(|e| {
        HdcError::new(ErrorCode::Component, format!("打开 {} 失败：{e}", path.display()))
    })?;
    let mut hasher = Md5::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            HdcError::new(ErrorCode::Component, format!("读取 {} 失败：{e}", path.display()))
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 设备端文件名（jar 里 agent 变体名 → 推送目标名）。
pub fn device_agent_path() -> &'static str {
    DEVICE_AGENT_PATH
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_server_variants_from_real_jar_names() {
        assert_eq!(
            server_variant_of("libscrcpy_server_unix_6.9-20260801.z.so"),
            Some(ServerKind::Unix(AssetVersion { major: 6, minor: 9 }))
        );
        assert_eq!(
            server_variant_of("libscrcpy_server_unix_6.3.1-20260113.z.so"),
            Some(ServerKind::Unix(AssetVersion { major: 6, minor: 3 }))
        );
        assert_eq!(
            server_variant_of("libscrcpy_server_5.10-20260114.z.so"),
            Some(ServerKind::Legacy510(AssetVersion { major: 5, minor: 10 }))
        );
        assert_eq!(
            server_variant_of("libscrcpy_server3.z.so"),
            Some(ServerKind::LegacyOne(3))
        );
        assert_eq!(
            server_variant_of("libscrcpy_server_emulator.z.so"),
            Some(ServerKind::Emulator)
        );
        assert_eq!(server_variant_of("uitest_agent_1.2.3.so"), None);
        assert_eq!(server_variant_of("random.so"), None);
    }

    #[test]
    fn unix_versions_sort_newest_first() {
        let mk = |name: &str| AssetFile {
            name: name.to_string(),
            path: PathBuf::from(name),
            md5: String::new(),
        };
        let assets = HdcAssets::sort(
            vec![
                mk("libscrcpy_server_unix_6.3.1-20260113.z.so"),
                mk("libscrcpy_server_unix_6.9-20260801.z.so"),
                mk("libscrcpy_server_unix_6.5-20260313.z.so"),
            ],
            vec![],
            PathBuf::from("test"),
        )
        .unwrap();
        let names: Vec<&str> = assets.servers.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names[0], "libscrcpy_server_unix_6.9-20260801.z.so");
        assert_eq!(names[2], "libscrcpy_server_unix_6.3.1-20260113.z.so");
    }

    #[test]
    fn server_candidates_filter_by_family() {
        let mk = |name: &str| AssetFile {
            name: name.to_string(),
            path: PathBuf::from(name),
            md5: String::new(),
        };
        let assets = HdcAssets::sort(
            vec![
                mk("libscrcpy_server_unix_6.5-20260313.z.so"),
                mk("libscrcpy_server1.z.so"),
                mk("libscrcpy_server_5.10-20260114.z.so"),
                mk("libscrcpy_server_emulator.z.so"),
            ],
            vec![],
            PathBuf::from("test"),
        )
        .unwrap();
        assert_eq!(assets.server_candidates(VariantFamily::ServerUnix6).len(), 1);
        assert_eq!(assets.server_candidates(VariantFamily::ServerLegacy1).len(), 1);
        assert_eq!(assets.server_candidates(VariantFamily::ServerLegacy510).len(), 1);
        assert_eq!(assets.server_candidates(VariantFamily::ServerEmulator).len(), 1);
    }

    #[test]
    fn agent_variant_selection_matches_jar_logic() {
        let mk = |name: &str| AssetFile {
            name: name.to_string(),
            path: PathBuf::from(name),
            md5: String::new(),
        };
        let agents = vec![
            mk("uitest_agent_1.1.3.so"),
            mk("uitest_agent_1.1.5.so"),
            mk("uitest_agent_1.1.12.so"),
            mk("uitest_agent_1.2.3.so"),
            mk("uitest_agent_x86_1.1.12.so"),
        ];
        let assets = HdcAssets::sort(vec![mk("libscrcpy_server1.z.so")], agents, PathBuf::from("t"))
            .unwrap();
        assert_eq!(
            assets.agent_for(AgentVariant::X86).unwrap().name,
            "uitest_agent_x86_1.1.12.so"
        );
        assert_eq!(assets.agent_for(AgentVariant::V1_1_3).unwrap().name, "uitest_agent_1.1.3.so");
        assert_eq!(
            assets.agent_for(AgentVariant::V1_1_12).unwrap().name,
            "uitest_agent_1.1.12.so"
        );
        assert_eq!(assets.agent_for(AgentVariant::V1_2_3).unwrap().name, "uitest_agent_1.2.3.so");
    }

    #[test]
    fn bundled_asset_candidates_walk_up_from_target_dir() {
        let exe_dir = Path::new("D:/proj/target/release");
        let candidates = bundled_asset_candidates_for(exe_dir);
        assert!(candidates.contains(&PathBuf::from("D:/proj/tools/hos-scrcpy")));
        assert!(candidates.contains(&PathBuf::from("D:/proj/target/release/hos-scrcpy")));
        assert!(candidates.len() <= 15);
    }

    #[test]
    fn find_jar_in_dir_and_has_assets() {
        let dir = std::env::temp_dir().join(format!("lrc-hdc-jar-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(find_jar_in(&dir).is_none());
        fs::write(dir.join("readme.txt"), b"x").unwrap();
        assert!(find_jar_in(&dir).is_none());
        fs::write(dir.join("hosScrcpy-1.0.20-beta.jar"), b"jar").unwrap();
        assert!(find_jar_in(&dir).is_some());
        assert!(!dir_has_assets(&dir));
        fs::write(dir.join("uitest_agent_1.2.3.so"), b"so").unwrap();
        assert!(dir_has_assets(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn md5_matches_known_vector() {
        let dir = std::env::temp_dir().join(format!("lrc-hdc-md5-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("a.bin");
        fs::write(&p, b"abc").unwrap();
        assert_eq!(file_md5(&p).unwrap(), "900150983cd24fb0d6963f7d28e17f72");
        let _ = fs::remove_dir_all(&dir);
    }
}