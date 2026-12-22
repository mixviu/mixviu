// SPDX-License-Identifier: MIT OR Apache-2.0
//! Main's uid/XDG directory rule, with a relocatable installation prefix.
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

mod dev_marker;
pub mod env;

pub type Result<T> = std::result::Result<T, String>;
pub const ROOT_VAR: &str = env::ROOT;
pub const DEFAULT_PREFIX: &str = "/opt/mix";
/// Historical assertion constant; runtime Share derives from the executable.
#[cfg(test)]
pub const DEFAULT_SHARE: &str = "/opt/mix/share";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Ord, PartialOrd)]
pub enum Root {
    Prefix,
    Share,
    Lib,
    Etc,
    Var,
    Run,
    Cache,
}
impl Root {
    pub const ALL: [Self; 7] = [
        Self::Prefix,
        Self::Share,
        Self::Lib,
        Self::Etc,
        Self::Var,
        Self::Run,
        Self::Cache,
    ];
    pub const fn name(self) -> &'static str {
        match self {
            Self::Prefix => "prefix",
            Self::Share => "share",
            Self::Lib => "lib",
            Self::Etc => "etc",
            Self::Var => "var",
            Self::Run => "run",
            Self::Cache => "cache",
        }
    }
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::Prefix => env::PREFIX,
            Self::Share => env::SHARE,
            Self::Lib => env::LIB,
            Self::Etc => env::ETC,
            Self::Var => env::VAR,
            Self::Run => env::RUN,
            Self::Cache => env::CACHE,
        }
    }
    pub fn parse(name: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|r| r.name() == name)
            .ok_or_else(|| format!("unknown MixViu root: {name}"))
    }
}

/// Original four-directory API. ALL and env_var retain main's contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dir {
    Etc,
    Var,
    Run,
    Share,
}
impl Dir {
    pub const ALL: [Self; 4] = [Self::Etc, Self::Var, Self::Run, Self::Share];
    pub const fn env_var(self) -> &'static str {
        self.root().env_var()
    }
    pub const fn root(self) -> Root {
        match self {
            Self::Etc => Root::Etc,
            Self::Var => Root::Var,
            Self::Run => Root::Run,
            Self::Share => Root::Share,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    System,
    User,
}
impl Tier {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "system" => Ok(Self::System),
            "user" => Ok(Self::User),
            _ => Err("tier must be system or user".into()),
        }
    }
    pub const fn uid(self) -> u32 {
        match self {
            Self::System => 0,
            Self::User => 1000,
        }
    }
}

/// Only consumed keys are read, using var_os. Empty variables are unset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environment {
    pub root: Option<PathBuf>,
    pub etc: Option<PathBuf>,
    pub var: Option<PathBuf>,
    pub run: Option<PathBuf>,
    pub share: Option<PathBuf>,
    pub lib: Option<PathBuf>,
    pub prefix: Option<PathBuf>,
    pub cache: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub xdg_data_home: Option<PathBuf>,
    pub xdg_runtime_dir: Option<PathBuf>,
    pub xdg_cache_home: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub uid: u32,
    /// Explicit executable input for pure tests. None preserves the historical
    /// install prefix in the legacy Dirs::resolve compatibility API.
    pub exe: Option<PathBuf>,
}
impl Environment {
    pub fn from_lookup(
        get: impl Fn(&str) -> Option<PathBuf>,
        uid: u32,
        exe: Option<PathBuf>,
    ) -> Self {
        let var = |key: &str| -> Option<PathBuf> { get(key).filter(|p| !p.as_os_str().is_empty()) };
        Self {
            root: var(ROOT_VAR),
            etc: var(env::ETC),
            var: var(env::VAR),
            run: var(env::RUN),
            share: var(env::SHARE),
            lib: var(env::LIB),
            prefix: var(env::PREFIX),
            cache: var(env::CACHE),
            xdg_config_home: var("XDG_CONFIG_HOME"),
            xdg_data_home: var("XDG_DATA_HOME"),
            xdg_runtime_dir: var("XDG_RUNTIME_DIR"),
            xdg_cache_home: var("XDG_CACHE_HOME"),
            home: var("HOME"),
            uid,
            exe,
        }
    }
    pub fn current() -> Self {
        Self::from_lookup(
            |name| std::env::var_os(name).map(PathBuf::from),
            current_uid(),
            std::fs::read_link("/proc/self/exe")
                .or_else(|_| std::env::current_exe())
                .ok(),
        )
    }
}
pub fn current_uid() -> u32 {
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    // SAFETY: getuid has no arguments, cannot fail, and does not mutate state.
    unsafe { getuid() }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    roots: BTreeMap<Root, PathBuf>,
}
pub type Layout = Dirs;
impl Dirs {
    /// Main's pure API. Invalid new prefix/layout input is a startup error;
    /// fallible consumers should use from_source instead of this expect.
    pub fn resolve(env: &Environment) -> Self {
        Self::from_source(env, "").expect("invalid MixViu startup layout")
    }
    /// Pure rule: override > MIX_ROOT > layout > uid tier. Share ignores MIX_ROOT
    /// and accepts only an absolute override, exactly as main did.
    pub fn from_source(env: &Environment, source: &str) -> Result<Self> {
        let settings = parse_layout(source)?;
        let prefix = match &env.prefix {
            Some(p) => p.clone(),
            None => match &env.exe {
                Some(exe) => prefix_from_exe(exe)?,
                None => PathBuf::from(DEFAULT_PREFIX),
            },
        };
        absolute(&prefix)?;
        let home = env.home.clone().unwrap_or_else(|| PathBuf::from("/root"));
        let xdg = |base: &Option<PathBuf>, default: &str| {
            base.clone()
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(default))
                .join("mix")
        };
        let choose = |root: Root, direct: &Option<PathBuf>, suffix: &str, fallback: PathBuf| {
            direct
                .clone()
                .or_else(|| env.root.as_ref().map(|r| r.join(suffix)))
                .or_else(|| settings.get(&root).cloned())
                .unwrap_or(fallback)
        };
        let user = env.uid != 0;
        let etc = choose(
            Root::Etc,
            &env.etc,
            "etc",
            if user {
                xdg(&env.xdg_config_home, ".config")
            } else {
                "/etc/mix".into()
            },
        );
        let var = choose(
            Root::Var,
            &env.var,
            "var",
            if user {
                xdg(&env.xdg_data_home, ".local/share")
            } else {
                "/var/lib/mix".into()
            },
        );
        let run = choose(
            Root::Run,
            &env.run,
            "run",
            if user {
                env.xdg_runtime_dir
                    .clone()
                    .filter(|p| p.is_absolute())
                    .map(|p| p.join("mix"))
                    .unwrap_or_else(|| "/tmp/mix-run".into())
            } else {
                "/run/mix".into()
            },
        );
        let cache = choose(
            Root::Cache,
            &env.cache,
            "cache",
            if user {
                xdg(&env.xdg_cache_home, ".cache")
            } else {
                "/var/cache/mix".into()
            },
        );
        let share = env
            .share
            .clone()
            .filter(|p| p.is_absolute())
            .or_else(|| settings.get(&Root::Share).cloned())
            .unwrap_or_else(|| prefix.join("share"));
        let lib = env
            .lib
            .clone()
            .filter(|p| p.is_absolute())
            .or_else(|| settings.get(&Root::Lib).cloned())
            .unwrap_or_else(|| prefix.join("lib"));
        Ok(Self {
            roots: BTreeMap::from([
                (Root::Prefix, prefix),
                (Root::Share, share),
                (Root::Lib, lib),
                (Root::Etc, etc),
                (Root::Var, var),
                (Root::Run, run),
                (Root::Cache, cache),
            ]),
        })
    }
    /// Future system rule with no layout file. See derived_with_layout.
    pub fn derived(prefix: &Path, env: &Environment) -> Result<Self> {
        Self::derived_with_layout(prefix, env, "")
    }
    /// Future system rule. layout.mx is an optional override, so for etc,
    /// var, run and cache: own variable > MIX_ROOT > layout > under the
    /// prefix. share and lib are installed data: own variable > layout >
    /// under the prefix (MIX_ROOT does not move them). User roots keep XDG
    /// below the same overrides and layout.
    pub fn derived_with_layout(prefix: &Path, env: &Environment, source: &str) -> Result<Self> {
        absolute(prefix).map_err(|e| format!("root prefix: {e}"))?;
        let settings = parse_layout(source)?;
        let inputs = Environment {
            prefix: Some(prefix.into()),
            ..env.clone()
        };
        let mut dirs = Self::from_source(&inputs, source)?;
        if env.uid == 0 {
            for (root, direct) in [
                (Root::Etc, &env.etc),
                (Root::Var, &env.var),
                (Root::Run, &env.run),
                (Root::Cache, &env.cache),
            ] {
                dirs.roots.insert(
                    root,
                    direct
                        .clone()
                        .or_else(|| env.root.as_ref().map(|p| p.join(root.name())))
                        .or_else(|| settings.get(&root).cloned())
                        .unwrap_or_else(|| prefix.join(root.name())),
                );
            }
        }
        // Unlike the legacy rule, this constructor refuses a relative or
        // `..`-bearing root from any override, for every root of either
        // tier (the user tier's XDG roots included), rather than passing it
        // on. A relative share or lib override is ignored, as in from_source.
        for (root, path) in &dirs.roots {
            absolute(path).map_err(|e| format!("root {}: {e}", root.name()))?;
        }
        Ok(dirs)
    }
    /// Explicit env, uid and executable inputs. from_source does no file I/O.
    pub fn from_environment(env: &Environment) -> Result<Self> {
        let mut env = env.clone();
        if let Some(exe) = &env.exe {
            env.exe = Some(exe.canonicalize().unwrap_or_else(|_| exe.clone()));
        }
        let prefix = Self::from_source(&env, "")?.try_root(Root::Prefix)?;
        Self::from_source(&env, &read_layout(&prefix)?)
    }
    pub fn from_lookup(get: impl Fn(&str) -> Option<PathBuf>) -> Result<Self> {
        let exe = std::fs::read_link("/proc/self/exe")
            .or_else(|_| std::env::current_exe())
            .map_err(|e| e.to_string())?;
        Self::from_environment(&Environment::from_lookup(get, current_uid(), Some(exe)))
    }
    /// Installer defaults ignore self-location, all MIX_ROOT overrides and files.
    pub fn defaults(tier: &str, prefix: Option<&Path>, inputs: &Environment) -> Result<Self> {
        let uid = Tier::parse(tier)?.uid();
        let prefix = match (prefix, uid) {
            (Some(p), _) => p.to_path_buf(),
            (None, 0) => DEFAULT_PREFIX.into(),
            _ => return Err("user installation defaults require --prefix".into()),
        };
        Self::from_source(
            &Environment {
                uid,
                prefix: Some(prefix),
                home: inputs.home.clone(),
                xdg_config_home: inputs.xdg_config_home.clone(),
                xdg_data_home: inputs.xdg_data_home.clone(),
                xdg_runtime_dir: inputs.xdg_runtime_dir.clone(),
                xdg_cache_home: inputs.xdg_cache_home.clone(),
                ..Environment::default()
            },
            "",
        )
    }
    pub fn get(&self, dir: Dir) -> &Path {
        &self.roots[&dir.root()]
    }
    pub fn try_root(&self, root: Root) -> Result<PathBuf> {
        self.roots
            .get(&root)
            .cloned()
            .ok_or_else(|| format!("unresolved root: {}", root.name()))
    }
    /// Startup convenience, with the same explicit expect contract as path().
    pub fn root(&self, root: Root) -> PathBuf {
        self.try_root(root).expect("unresolved MixViu startup root")
    }
    pub fn path(&self, root: Root, rel: impl AsRef<Path>) -> Result<PathBuf> {
        let mut tail = PathBuf::new();
        for part in rel.as_ref().components() {
            match part {
                Component::Normal(s) => tail.push(s),
                Component::CurDir => {}
                Component::ParentDir if tail.pop() => {}
                _ => return Err("MixViu relative path escapes its root".into()),
            }
        }
        // join("") appends a trailing slash; an empty rel names the root itself.
        let root = self.try_root(root)?;
        Ok(if tail.as_os_str().is_empty() {
            root
        } else {
            root.join(tail)
        })
    }
    pub fn resolve_path(&self, value: &str) -> Result<PathBuf> {
        if let Some(logical) = value.strip_prefix("mix:") {
            let (root, rel) = logical.split_once('/').unwrap_or((logical, ""));
            self.path(Root::parse(root)?, rel)
        } else {
            Ok(value.into())
        }
    }
}

/// Pure derivation from an already canonical executable. from_environment
/// canonicalises explicit inputs; current() obtains the real /proc target.
pub fn prefix_from_exe(exe: &Path) -> Result<PathBuf> {
    // Cargo binaries use the default prefix. Cargo 1.100 stores test
    // executables and their fingerprints together under build/<crate>/<unit>.
    let dir = exe.parent();
    let old_build = [dir, dir.and_then(Path::parent)]
        .into_iter()
        .flatten()
        .any(|d| d.join(".fingerprint").is_dir());
    let profile_binary = dir.is_some_and(|d| d.join(".cargo-lock").is_file());
    let unit_binary = dir.is_some_and(|out| {
        out.file_name().is_some_and(|name| name == "out")
            && out
                .ancestors()
                .nth(3)
                .and_then(Path::file_name)
                .is_some_and(|name| name == "build")
            && out.with_file_name("fingerprint").is_dir()
    });
    if old_build || profile_binary || unit_binary {
        return Ok(PathBuf::from(DEFAULT_PREFIX));
    }
    let prefix = exe
        .parent()
        .and_then(Path::parent)
        .ok_or("executable has no prefix parent")?
        .to_path_buf();
    absolute(&prefix)?;
    Ok(prefix)
}
/// Installed executable shape check, independent of legacy cargo-tree rules.
/// `/bin/mix` gives the prefix `/`: the rootfs-install case, where the
/// binary is the system's own and the roots are `/share`, `/etc` and so on.
pub fn prefix_from_exe_strict(exe: &Path) -> Result<PathBuf> {
    let bin = exe
        .parent()
        .filter(|p| p.file_name().is_some_and(|n| n == "bin"))
        .ok_or("not an installed binary: set the prefix override")?;
    let prefix = bin.parent().ok_or("executable has no prefix parent")?;
    absolute(prefix)?;
    Ok(prefix.into())
}
fn absolute(path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path.components().any(|c| c == Component::ParentDir)
        || path
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .any(|c| c.is_ascii_control())
    {
        Err(format!(
            "MixViu root must be an absolute path without '..' or controls: {}",
            path.display()
        ))
    } else {
        Ok(())
    }
}
fn read_layout(prefix: &Path) -> Result<String> {
    use std::io::Read;
    let file = prefix.join("layout.mx");
    let mut input = match std::fs::File::open(&file) {
        Ok(f) => f.take(65537),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() > 65536 {
        return Err("layout.mx exceeds 64 KiB".into());
    }
    String::from_utf8(bytes).map_err(|_| "layout.mx is not UTF-8".into())
}

// Capture environment once, read layout.mx once, and resolve each tier
// independently on first use.
static INPUTS: OnceLock<Environment> = OnceLock::new();
/// The layout text and its parse result, or the prefix or read error.
static LAYOUT_FILE: OnceLock<Result<(String, Result<()>)>> = OnceLock::new();
static PROCESS: OnceLock<Result<Layout>> = OnceLock::new();
static USER: OnceLock<Result<Layout>> = OnceLock::new();
static SYSTEM: OnceLock<Result<Layout>> = OnceLock::new();
pub(crate) fn inputs() -> &'static Environment {
    INPUTS.get_or_init(Environment::current)
}
/// The prefix whose env.mx holds installed defaults: the prefix override,
/// else the strict installed-binary rule. A binary outside a `bin`
/// directory (a cargo tree) has none, so it never reads a host install's
/// defaults.
pub(crate) fn settings_prefix(env: &Environment) -> Result<Option<PathBuf>> {
    match (&env.prefix, &env.exe) {
        (Some(prefix), _) => absolute(prefix).map(|()| Some(prefix.clone())),
        (None, Some(exe)) => Ok(prefix_from_exe_strict(exe).ok()),
        (None, None) => Ok(None),
    }
}
fn layout_file() -> Result<&'static (String, Result<()>)> {
    LAYOUT_FILE
        .get_or_init(|| {
            // The prefix does not depend on the uid, so every tier shares it.
            let prefix = Layout::from_source(inputs(), "")?.try_root(Root::Prefix)?;
            let source = read_layout(&prefix)?;
            let parsed = parse_layout(&source).map(drop);
            Ok((source, parsed))
        })
        .as_ref()
        .map_err(Clone::clone)
}
fn snapshot(tier: Option<Tier>) -> Result<&'static Layout> {
    let cache = match tier {
        None => &PROCESS,
        Some(Tier::User) => &USER,
        Some(Tier::System) => &SYSTEM,
    };
    cache
        .get_or_init(|| {
            let mut env = inputs().clone();
            if let Some(tier) = tier {
                env.uid = tier.uid();
            }
            let (source, parsed) = layout_file()?;
            let source = match parsed {
                Ok(()) => source.as_str(),
                // Only the explicit user tier survives a layout that was read
                // but does not parse (an absent file reads as empty). A read
                // error (permissions, I/O, size, non-UTF-8) fails every tier,
                // and the process tier keeps the start-up error it always
                // raised.
                Err(_) if tier == Some(Tier::User) => "",
                Err(e) => return Err(e.clone()),
            };
            Layout::from_source(&env, source)
        })
        .as_ref()
        .map_err(Clone::clone)
}
impl Layout {
    pub fn discover() -> Result<Self> {
        snapshot(None).cloned()
    }
    pub fn for_tier(tier: Tier) -> Result<Self> {
        snapshot(Some(tier)).cloned()
    }
}
pub fn try_root(root: Root) -> Result<PathBuf> {
    snapshot(None)?.try_root(root)
}
pub fn try_system(root: Root) -> Result<PathBuf> {
    snapshot(Some(Tier::System))?.try_root(root)
}
/// True when Run matches the uid tier default, ignoring MIX_RUN, MIX_ROOT and layout.mx.
/// An override equal to that default still counts as default.
pub fn run_root_is_tier_default(env: &Environment, dirs: &Dirs) -> Result<bool> {
    let bare = Environment {
        run: None,
        root: None,
        ..env.clone()
    };
    Ok(Dirs::from_source(&bare, "")?.try_root(Root::Run)? == dirs.try_root(Root::Run)?)
}
/// A historical fixed FHS fallback, explicitly independent of process
/// overrides. APIs that promised to ignore MIX_RUN (native bus fallback)
/// or kept storage at a fixed system path use this rather than moving data.
pub fn system_default(root: Root) -> Result<PathBuf> {
    if matches!(root, Root::Prefix | Root::Share | Root::Lib) {
        return Err("installed roots require self-location".into());
    }
    static DEFAULTS: OnceLock<Result<Layout>> = OnceLock::new();
    DEFAULTS
        .get_or_init(|| Layout::defaults("system", None, &Environment::default()))
        .as_ref()
        .map_err(Clone::clone)?
        .try_root(root)
}
/// Startup convenience. Invalid layout is a startup error; fallible operations
/// should use try_root/try_system/resolve instead.
pub fn root(root: Root) -> PathBuf {
    try_root(root).expect("invalid MixViu startup layout")
}
/// Explicit system tier, retaining per-root override/MIX_ROOT/layout precedence.
pub fn system(root: Root) -> PathBuf {
    try_system(root).expect("invalid MixViu system startup layout")
}
pub fn path(dir: Dir) -> PathBuf {
    root(dir.root())
}
pub fn bin(rel: impl AsRef<Path>) -> PathBuf {
    snapshot(None)
        .and_then(|s| s.path(Root::Prefix, Path::new("bin").join(rel)))
        .expect("invalid MixViu startup binary path")
}
pub fn share(rel: impl AsRef<Path>) -> PathBuf {
    snapshot(None)
        .and_then(|s| s.path(Root::Share, rel))
        .expect("invalid MixViu startup shared path")
}
pub fn resolve(value: impl AsRef<str>) -> Result<PathBuf> {
    snapshot(None)?.resolve_path(value.as_ref())
}

mod document;
mod env_document;
#[cfg(test)]
mod env_tests;
/// Strict, bounded data, exported for cross-parser contract tests.
pub fn parse_layout(source: &str) -> Result<BTreeMap<Root, PathBuf>> {
    document::parse(source)
}

#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod binaries_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn user() -> Environment {
        Environment {
            home: Some(PathBuf::from("/home/user")),
            uid: 1000,
            ..Environment::default()
        }
    }

    fn system() -> Environment {
        Environment {
            home: Some(PathBuf::from("/root")),
            uid: 0,
            ..Environment::default()
        }
    }

    #[test]
    fn run_root_tier_defaults_cover_root_and_user_with_or_without_xdg() {
        for uid in [0, 1000] {
            for xdg in [None, Some(PathBuf::from("/run/user/1000"))] {
                let env = Environment {
                    uid,
                    xdg_runtime_dir: xdg.clone(),
                    ..user()
                };
                let expected = if uid == 0 {
                    PathBuf::from("/run/mix")
                } else {
                    xdg.map_or_else(|| PathBuf::from("/tmp/mix-run"), |path| path.join("mix"))
                };
                let dirs = Dirs::from_source(&env, "").unwrap();
                assert_eq!(dirs.try_root(Root::Run).unwrap(), expected);
                assert!(run_root_is_tier_default(&env, &dirs).unwrap());
            }
        }
    }

    #[test]
    fn run_root_overrides_and_layout_place_both_uid_tiers() {
        for base in [system(), user()] {
            let env = Environment {
                run: Some("/session/run".into()),
                ..base.clone()
            };
            let dirs = Dirs::from_source(&env, "").unwrap();
            assert!(!run_root_is_tier_default(&env, &dirs).unwrap());
            let env = Environment {
                root: Some("/session".into()),
                ..base.clone()
            };
            let dirs = Dirs::from_source(&env, "").unwrap();
            assert!(!run_root_is_tier_default(&env, &dirs).unwrap());
            let dirs = Dirs::from_source(&base, "run: '/session/run'").unwrap();
            assert!(!run_root_is_tier_default(&base, &dirs).unwrap());
            let dirs = Dirs::from_source(&base, "var: '/session/var'").unwrap();
            assert!(run_root_is_tier_default(&base, &dirs).unwrap());
        }
    }

    #[test]
    fn run_root_overrides_equal_to_the_tier_default_still_count_as_default() {
        for base in [system(), user()] {
            let run = Dirs::from_source(&base, "")
                .unwrap()
                .try_root(Root::Run)
                .unwrap();
            let env = Environment {
                run: Some(run.clone()),
                ..base.clone()
            };
            let dirs = Dirs::from_source(&env, "").unwrap();
            assert!(run_root_is_tier_default(&env, &dirs).unwrap());
            let dirs = Dirs::from_source(&base, &format!("run: '{}'", run.display())).unwrap();
            assert!(run_root_is_tier_default(&base, &dirs).unwrap());
        }
    }

    #[test]
    fn overrides_win_over_everything() {
        let env = Environment {
            root: Some(PathBuf::from("/srv/mix")),
            etc: Some(PathBuf::from("/sandbox/etc")),
            var: Some(PathBuf::from("/sandbox/var")),
            run: Some(PathBuf::from("/sandbox/run")),
            share: Some(PathBuf::from("/sandbox/share")),
            ..user()
        };
        let dirs = Dirs::resolve(&env);
        assert_eq!(dirs.get(Dir::Etc), Path::new("/sandbox/etc"));
        assert_eq!(dirs.get(Dir::Var), Path::new("/sandbox/var"));
        assert_eq!(dirs.get(Dir::Run), Path::new("/sandbox/run"));
        assert_eq!(dirs.get(Dir::Share), Path::new("/sandbox/share"));
    }

    #[test]
    fn a_root_places_etc_var_and_run_under_it_for_user_and_system() {
        for mut env in [user(), system()] {
            env.root = Some(PathBuf::from("/srv/mix"));
            let dirs = Dirs::resolve(&env);
            assert_eq!(dirs.get(Dir::Etc), Path::new("/srv/mix/etc"));
            assert_eq!(dirs.get(Dir::Var), Path::new("/srv/mix/var"));
            assert_eq!(dirs.get(Dir::Run), Path::new("/srv/mix/run"));
            // Share is installed data, not part of the root.
            assert_eq!(dirs.get(Dir::Share), Path::new(DEFAULT_SHARE));
        }
    }

    #[test]
    fn a_user_without_a_root_gets_the_xdg_defaults_under_home() {
        let dirs = Dirs::resolve(&user());
        assert_eq!(dirs.get(Dir::Etc), Path::new("/home/user/.config/mix"));
        assert_eq!(dirs.get(Dir::Var), Path::new("/home/user/.local/share/mix"));
        assert_eq!(dirs.get(Dir::Run), Path::new("/tmp/mix-run"));
        assert_eq!(dirs.get(Dir::Share), Path::new(DEFAULT_SHARE));
    }

    #[test]
    fn a_user_with_xdg_variables_gets_mix_under_them() {
        let env = Environment {
            xdg_config_home: Some(PathBuf::from("/home/user/cfg")),
            xdg_data_home: Some(PathBuf::from("/home/user/data")),
            xdg_runtime_dir: Some(PathBuf::from("/run/user/1000")),
            ..user()
        };
        let dirs = Dirs::resolve(&env);
        assert_eq!(dirs.get(Dir::Etc), Path::new("/home/user/cfg/mix"));
        assert_eq!(dirs.get(Dir::Var), Path::new("/home/user/data/mix"));
        assert_eq!(dirs.get(Dir::Run), Path::new("/run/user/1000/mix"));
    }

    #[test]
    fn relative_xdg_variables_are_ignored() {
        let env = Environment {
            xdg_config_home: Some(PathBuf::from("cfg")),
            xdg_data_home: Some(PathBuf::from("data")),
            xdg_runtime_dir: Some(PathBuf::from("run")),
            ..user()
        };
        let dirs = Dirs::resolve(&env);
        assert_eq!(dirs.get(Dir::Etc), Path::new("/home/user/.config/mix"));
        assert_eq!(dirs.get(Dir::Var), Path::new("/home/user/.local/share/mix"));
        assert_eq!(dirs.get(Dir::Run), Path::new("/tmp/mix-run"));
    }

    #[test]
    fn root_user_without_a_root_gets_the_system_directories() {
        let dirs = Dirs::resolve(&system());
        assert_eq!(dirs.get(Dir::Etc), Path::new("/etc/mix"));
        assert_eq!(dirs.get(Dir::Var), Path::new("/var/lib/mix"));
        assert_eq!(dirs.get(Dir::Run), Path::new("/run/mix"));
        assert_eq!(dirs.get(Dir::Share), Path::new(DEFAULT_SHARE));
        // XDG variables do not move root's directories.
        let env = Environment {
            xdg_config_home: Some(PathBuf::from("/root/cfg")),
            ..system()
        };
        assert_eq!(Dirs::resolve(&env).get(Dir::Etc), Path::new("/etc/mix"));
    }

    #[test]
    fn no_home_falls_back_to_root_home() {
        let env = Environment {
            home: None,
            ..user()
        };
        assert_eq!(
            Dirs::resolve(&env).get(Dir::Etc),
            Path::new("/root/.config/mix")
        );
    }

    #[test]
    fn share_takes_only_an_absolute_override() {
        let absolute = Environment {
            share: Some(PathBuf::from("/srv/resources")),
            ..user()
        };
        assert_eq!(
            Dirs::resolve(&absolute).get(Dir::Share),
            Path::new("/srv/resources")
        );
        let relative = Environment {
            share: Some(PathBuf::from("relative")),
            ..user()
        };
        assert_eq!(
            Dirs::resolve(&relative).get(Dir::Share),
            Path::new(DEFAULT_SHARE)
        );
    }

    #[test]
    fn every_dir_has_its_own_variable() {
        let vars: Vec<&str> = Dir::ALL.iter().map(|d| d.env_var()).collect();
        assert_eq!(vars, [env::ETC, env::VAR, env::RUN, env::SHARE]);
    }

    #[test]
    fn path_resolves_from_the_process_and_is_stable() {
        const CHILD: &str = env::test::TEST_PATH_CACHE;
        if std::env::var_os(CHILD).is_none() {
            struct Scratch(PathBuf);
            impl Drop for Scratch {
                fn drop(&mut self) {
                    let _ = std::fs::remove_dir_all(&self.0);
                }
            }
            let prefix = Scratch(
                std::env::temp_dir().join(format!("mix-path-cache-{}", std::process::id())),
            );
            std::fs::create_dir(&prefix.0).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::path_resolves_from_the_process_and_is_stable",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env(env::PREFIX, &prefix.0)
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout)
                        .contains("test result: ok. 1 passed"),
                "cache test child failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        assert!(
            std::env::var_os(env::PREFIX).is_some(),
            "cache test needs an explicit prefix"
        );
        // Whatever the environment, the cached answer is the rule applied
        // to it, and the same on every call.
        let first = path(Dir::Etc);
        assert_eq!(first, Dirs::resolve(&Environment::current()).get(Dir::Etc));
        assert_eq!(path(Dir::Etc), first);
    }
}
