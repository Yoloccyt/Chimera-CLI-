//! 工具资源访问契约 —— Windows 路径前缀规范化与保守冲突判定（L0 受控纯逻辑）。
//!
//! 对应架构层: **L0 Contracts**（`nexus-contracts` umbrella，`spec/` 组）。
//!
//! # 语义
//!
//! - [`ResourceRef::Path`] 在进入 [`AccessSet`] 时按宿主平台做纯词法规范化：
//!   Windows 统一斜杠、ASCII 大小写、`.` / `..`、盘符与 UNC；Unix 保留大小写并
//!   规范化 `/`、`.` / `..`，反斜杠路径视为无法确定身份。
//! - 无法安全规范化的路径（NUL、设备路径、Windows 非 ASCII、越出根目录等）降为
//!   [`ResourceRef::Unknown`]，不得猜测其身份。
//! - [`ResourceRef::Unknown`] 与任意集合冲突；[`ResourceRef::Exclusive`] 表示
//!   全局独占访问，也与任意集合冲突。
//! - 路径冲突按**路径组件前缀**判定，而非字符串前缀；`repo` 不与 `repository`
//!   冲突。Endpoint / Env / Process 仅按精确身份冲突。
//!
//! 本模块无 IO、无 async、无随机；全部判定是确定性的受控纯逻辑（ADR-033）。

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// 工具调用可能访问的资源身份。
///
/// `Path` 载荷在构造后仍可未经 [`AccessSet`] 直接比较；需要规范化语义时必须
/// 使用 [`ResourceRef::path`] 或将值插入 [`AccessSet`]。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ResourceRef {
    /// 文件或目录路径。集合 insertion 会执行 Windows 词法规范化。
    Path(String),
    /// 远端 endpoint；按完整字符串精确匹配。
    Endpoint(String),
    /// 环境变量；按变量名精确匹配。
    Env(String),
    /// 进程身份；按调用方提供的稳定 PID/进程标识精确匹配。
    Process(String),
    /// 全局独占访问；与其他任意访问集合冲突。
    Exclusive,
    /// 无法归一的资源；与其他任意访问集合冲突。
    Unknown,
}

impl ResourceRef {
    /// 构造路径资源；无法安全规范化时返回 [`ResourceRef::Unknown`]。
    #[must_use]
    pub fn path(path: impl Into<String>) -> Self {
        let path = path.into();
        normalize_platform_path(&path).map_or(Self::Unknown, Self::Path)
    }

    /// 构造 endpoint 资源。
    #[must_use]
    pub fn endpoint(endpoint: impl Into<String>) -> Self {
        Self::Endpoint(endpoint.into())
    }

    /// 构造环境变量资源。
    #[must_use]
    pub fn env(name: impl Into<String>) -> Self {
        Self::Env(name.into())
    }

    /// 构造进程资源。
    #[must_use]
    pub fn process(identity: impl Into<String>) -> Self {
        Self::Process(identity.into())
    }
}

/// 工具资源类别，供调度器区分 CPU、I/O、网络与全局独占工作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolClass {
    /// CPU 密集型工作。
    Cpu,
    /// 本地或远端 I/O。
    #[default]
    Io,
    /// 网络请求。
    Network,
    /// 必须与其他工具调用全局串行。
    Exclusive,
}

/// 一次工具调用声明的资源集合。
///
/// 读集合之间可并行；任一写参与时按组件前缀/精确身份冲突。空集合表示
/// “不访问资源”，不产生冲突；显式 [`ResourceRef::Unknown`] 或
/// [`ResourceRef::Exclusive`] 则始终冲突。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessSet {
    reads: BTreeSet<ResourceRef>,
    writes: BTreeSet<ResourceRef>,
}

impl AccessSet {
    /// 构造保守未知访问集合。
    #[must_use]
    pub fn unknown() -> Self {
        [ResourceRef::Unknown].into_iter().collect()
    }

    /// 构造只读访问集合。
    #[must_use]
    pub fn read(resource: ResourceRef) -> Self {
        Self::default().with_read(resource)
    }

    /// 构造可写访问集合。
    #[must_use]
    pub fn write(resource: ResourceRef) -> Self {
        Self::default().with_write(resource)
    }

    /// 插入写资源；兼容旧 API，路径再次规范化。
    pub fn insert(&mut self, resource: ResourceRef) {
        self.insert_write(resource);
    }

    /// 插入读资源；路径再次规范化，以防调用方直接构造 [`ResourceRef::Path`]。
    pub fn insert_read(&mut self, resource: ResourceRef) {
        self.reads.insert(normalize_resource(resource));
    }

    /// 插入写资源；路径再次规范化，以防调用方直接构造 [`ResourceRef::Path`]。
    pub fn insert_write(&mut self, resource: ResourceRef) {
        self.writes.insert(normalize_resource(resource));
    }

    /// 插入读资源并返回自身，便于链式构造。
    #[must_use]
    pub fn with_read(mut self, resource: ResourceRef) -> Self {
        self.insert_read(resource);
        self
    }

    /// 插入写资源并返回自身，便于链式构造。
    #[must_use]
    pub fn with_write(mut self, resource: ResourceRef) -> Self {
        self.insert_write(resource);
        self
    }

    /// 插入写资源并返回自身；兼容旧链式 API。
    #[must_use]
    pub fn with_inserted(mut self, resource: ResourceRef) -> Self {
        self.insert_write(resource);
        self
    }

    /// 是否包含无法归一的资源。
    #[must_use]
    pub fn has_unknown(&self) -> bool {
        self.reads.contains(&ResourceRef::Unknown) || self.writes.contains(&ResourceRef::Unknown)
    }

    /// 是否包含全局独占访问。
    #[must_use]
    pub fn is_exclusive(&self) -> bool {
        self.reads.contains(&ResourceRef::Exclusive)
            || self.writes.contains(&ResourceRef::Exclusive)
    }

    /// 资源数量（Unknown / Exclusive 各计一个身份）。
    #[must_use]
    pub fn len(&self) -> usize {
        self.reads.len() + self.writes.len()
    }

    /// 是否不访问任何资源。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.reads.is_empty() && self.writes.is_empty()
    }

    /// 按规范化身份顺序迭代读集合。
    pub fn reads(&self) -> impl Iterator<Item = &ResourceRef> {
        self.reads.iter()
    }

    /// 按规范化身份顺序迭代写集合。
    pub fn writes(&self) -> impl Iterator<Item = &ResourceRef> {
        self.writes.iter()
    }

    /// 按规范化身份顺序迭代全部资源（兼容旧 API）。
    pub fn iter(&self) -> impl Iterator<Item = &ResourceRef> {
        self.reads.iter().chain(self.writes.iter())
    }
}

impl FromIterator<ResourceRef> for AccessSet {
    fn from_iter<T: IntoIterator<Item = ResourceRef>>(iter: T) -> Self {
        let mut set = Self::default();
        for resource in iter {
            set.insert(resource);
        }
        set
    }
}

impl<'a> IntoIterator for &'a AccessSet {
    type Item = &'a ResourceRef;
    type IntoIter = std::vec::IntoIter<&'a ResourceRef>;

    fn into_iter(self) -> Self::IntoIter {
        self.reads
            .iter()
            .chain(self.writes.iter())
            .collect::<Vec<_>>()
            .into_iter()
    }
}

/// 判断两个访问集合是否必须串行。
///
/// 判定对称且单调：向任一集合添加资源不会消除已有冲突。Unknown / Exclusive
/// 优先于逐资源比较；两个空集合不冲突。
#[must_use]
pub fn conflicts(left: &AccessSet, right: &AccessSet) -> bool {
    if left.has_unknown() || right.has_unknown() || left.is_exclusive() || right.is_exclusive() {
        return true;
    }

    left.writes.iter().any(|resource| {
        right
            .reads
            .iter()
            .chain(right.writes.iter())
            .any(|other| resources_conflict(resource, other))
    }) || right.writes.iter().any(|resource| {
        left.reads
            .iter()
            .any(|other| resources_conflict(resource, other))
    })
}

fn normalize_resource(resource: ResourceRef) -> ResourceRef {
    match resource {
        ResourceRef::Path(path) => ResourceRef::path(path),
        other => other,
    }
}

fn resources_conflict(left: &ResourceRef, right: &ResourceRef) -> bool {
    match (left, right) {
        (ResourceRef::Path(left), ResourceRef::Path(right)) => path_prefix_conflicts(left, right),
        (ResourceRef::Endpoint(left), ResourceRef::Endpoint(right)) => left == right,
        (ResourceRef::Env(left), ResourceRef::Env(right)) => left == right,
        (ResourceRef::Process(left), ResourceRef::Process(right)) => left == right,
        (ResourceRef::Unknown, _) | (_, ResourceRef::Unknown) => true,
        (ResourceRef::Exclusive, _) | (_, ResourceRef::Exclusive) => true,
        _ => false,
    }
}

fn path_prefix_conflicts(left: &str, right: &str) -> bool {
    component_prefix(left, right) || component_prefix(right, left)
}

fn component_prefix(parent: &str, child: &str) -> bool {
    if parent == child {
        return true;
    }
    if parent.ends_with('\\') || parent.ends_with('/') {
        return child.starts_with(parent);
    }
    child.strip_prefix(parent).is_some_and(|suffix| {
        #[cfg(windows)]
        {
            suffix.starts_with('\\')
        }
        #[cfg(not(windows))]
        {
            suffix.starts_with('/')
        }
    })
}

fn normalize_platform_path(path: &str) -> Option<String> {
    #[cfg(windows)]
    {
        normalize_windows_path(path)
    }
    #[cfg(not(windows))]
    {
        normalize_unix_path(path)
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn normalize_unix_path(path: &str) -> Option<String> {
    if path.is_empty() || path.chars().any(char::is_control) || path.contains('\\') {
        return None;
    }
    let rooted = path.starts_with('/');
    let mut components: Vec<&str> = Vec::new();
    for component in path.split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        if component == ".." {
            if components.last().is_some_and(|last| *last != "..") {
                components.pop();
            } else if rooted {
                return None;
            } else {
                components.push(component);
            }
        } else {
            components.push(component);
        }
    }
    if components.is_empty() {
        return rooted.then(|| "/".to_string());
    }
    let normalized = components.join("/");
    Some(if rooted {
        format!("/{normalized}")
    } else {
        normalized
    })
}

#[cfg(windows)]
fn normalize_windows_path(path: &str) -> Option<String> {
    if path.is_empty()
        || !path.is_ascii()
        || path.chars().any(char::is_control)
        || path.contains(['<', '>', '"', '|', '?', '*'])
        || path
            .match_indices(':')
            .any(|(index, _)| index != 1 || !is_drive_path(path))
    {
        return None;
    }

    let unified = path.replace('/', "\\");
    if unified.starts_with("\\\\?\\") || unified.starts_with("\\\\.\\") {
        return None;
    }

    let (prefix, rest) = if let Some(rest) = unified.strip_prefix("\\\\") {
        let mut components = rest.split('\\');
        let server = components.next()?;
        let share = components.next()?;
        if server.is_empty() || share.is_empty() {
            return None;
        }
        (
            format!("\\\\{}\\{}\\", ascii_lower(server), ascii_lower(share)),
            components,
        )
    } else if is_drive_path(&unified) {
        if unified.as_bytes().get(1) != Some(&b':') {
            return None;
        }
        let drive = ascii_lower(&unified[..1]);
        let rest = unified[2..].strip_prefix('\\').unwrap_or(&unified[2..]);
        if unified[2..].starts_with('\\') {
            (format!("{drive}:\\"), rest.split('\\'))
        } else {
            (format!("{drive}:"), rest.split('\\'))
        }
    } else if unified.starts_with('\\') {
        // 无盘符的绝对路径依赖当前盘符，无法仅靠词法确定资源身份。
        return None;
    } else {
        (String::new(), unified.split('\\'))
    };

    let rooted = prefix.ends_with('\\');
    let mut components: Vec<String> = Vec::new();
    for component in rest {
        if component.is_empty() || component == "." {
            continue;
        }
        if component == ".." {
            if components.last().is_some_and(|last| last != "..") {
                components.pop();
            } else if rooted {
                return None;
            } else {
                components.push("..".to_string());
            }
            continue;
        }
        if is_windows_reserved_name(component)
            || component.ends_with('.')
            || component.ends_with(' ')
        {
            return None;
        }
        components.push(ascii_lower(component));
    }

    if components.is_empty() {
        return if prefix.is_empty() {
            None
        } else {
            Some(prefix)
        };
    }
    if prefix.is_empty() {
        Some(components.join("\\"))
    } else {
        Some(format!("{prefix}{}", components.join("\\")))
    }
}

fn is_drive_path(path: &str) -> bool {
    path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && path.as_bytes().get(1) == Some(&b':')
}

fn ascii_lower(value: &str) -> String {
    value.to_ascii_lowercase()
}

fn is_windows_reserved_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or_default();
    matches!(
        stem.to_ascii_lowercase().as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}
