//! Resolve data targets relative to the tool's working directory, not the shim's.
use std::{
    collections::HashSet,
    env,
    path::{Path, PathBuf},
};
use w2g_core::credentials::CredentialKey;
use w2g_core::paths::{
    DEFAULT_CONFIG_FILENAME, DEFAULT_DB_FILENAME, resolve_app_home_with, resolve_config_lock_path,
    resolve_path, resolve_path_from_root,
};

use super::shell_rules::{scan_quoted, split_flag_value};

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Kind {
    Database,
    File,
    Secret,
    Backups,
}

#[derive(Clone, Default)]
pub(super) struct LocationEnv {
    w2g_home: Option<String>,
    exe: Option<PathBuf>,
    local_app_data: Option<String>,
    credentials_dir: Option<PathBuf>,
}

impl LocationEnv {
    fn current() -> Self {
        Self {
            w2g_home: env::var("W2G_HOME").ok(),
            exe: env::current_exe().ok(),
            local_app_data: env::var("LOCALAPPDATA").ok(),
            credentials_dir: ["W2G_CREDENTIALS_DIR", "CREDENTIALS_DIRECTORY"]
                .into_iter()
                .filter_map(env::var_os)
                .find(|dir| !dir.is_empty())
                .map(PathBuf::from),
        }
    }
}

#[derive(Clone)]
pub(super) struct Library {
    cwd: PathBuf,
    env: LocationEnv,
    home: PathBuf,
    files: HashSet<(PathBuf, Kind)>,
}

impl Library {
    pub fn new(cwd: Option<&Path>) -> Self {
        Self::with_env(cwd.unwrap_or(Path::new(".")), LocationEnv::current())
    }

    pub(super) fn with_env(cwd: &Path, env: LocationEnv) -> Self {
        let mut lib = Self {
            cwd: resolve_path(cwd),
            env,
            home: PathBuf::new(),
            files: HashSet::new(),
        };
        lib.register_location();
        lib
    }

    pub(super) fn change_dir(&mut self, raw: &str) {
        self.cwd = self.path(raw);
        self.register_location();
    }

    fn register_location(&mut self) {
        let home = resolve_app_home_with(
            None,
            self.env.w2g_home.as_deref(),
            Some(&self.cwd),
            self.env.exe.as_deref(),
            self.env.local_app_data.as_deref(),
        );
        let home = resolve_path_from_root(&self.cwd, &home);
        self.add_home(&home);
        self.home = home;
        if let Some(dir) = &self.env.credentials_dir {
            for key in [CredentialKey::GpAuthData, CredentialKey::WeiboCookie] {
                let file = dir.join(key.account_name());
                self.files
                    .insert((resolve_path_from_root(&self.cwd, &file), Kind::Secret));
            }
        }
    }

    fn add_home(&mut self, home: &Path) {
        self.add_db(resolve_path(&home.join(DEFAULT_DB_FILENAME)));
        self.add_config(resolve_path(&home.join(DEFAULT_CONFIG_FILENAME)));
        self.files
            .insert((resolve_path(&home.join("backups")), Kind::Backups));
        for name in [
            "studio-preferences.json",
            "studio-window-size.json",
            "studio-dashboard-cache.json",
            ".search_rpc_budget.json",
            // Keep the home-local lock protected even if config.toml is retargeted.
            ".config.toml.lock",
            ".search_rpc_budget.lock",
            ".gphotos_maint.lock",
        ] {
            self.files
                .insert((resolve_path_from_root(home, Path::new(name)), Kind::File));
        }
        self.files.insert((
            resolve_path_from_root(home, Path::new(".weibo_visitor_cache.json")),
            Kind::Secret,
        ));
    }

    fn add_config(&mut self, config: PathBuf) {
        self.files
            .insert((resolve_config_lock_path(&config), Kind::File));
        self.files.insert((config, Kind::File));
    }

    fn add_db(&mut self, db: PathBuf) {
        self.files.insert((
            resolve_path(&db.with_file_name(".weibo2gphotos.lock")),
            Kind::File,
        ));
        self.files.insert((
            resolve_path(&db.with_file_name(".weibo2gphotos.app.lock")),
            Kind::Secret,
        ));
        self.files.insert((db, Kind::Database));
    }

    // Explicit CLI targets also remain protected in the rest of the same shell request.
    pub fn add_cli_paths(&mut self, args: &[String]) {
        let value = |flag: &str| {
            args.iter().enumerate().find_map(|(i, arg)| {
                if arg == flag {
                    args.get(i + 1).map(String::as_str)
                } else {
                    split_flag_value(arg)
                        .filter(|(k, _)| *k == flag)
                        .map(|(_, v)| v)
                }
            })
        };
        let home = value("--home").map(|p| self.path(p));
        if let Some(dir) = &home {
            self.add_home(dir);
        }
        // Relative overrides are based on cwd unless --home was supplied.
        let root = home.as_deref().unwrap_or(&self.cwd);
        let db = value("--db").map(|p| self.at(root, p));
        if let Some(cfg) = value("--config") {
            self.add_config(self.at(root, cfg));
        }
        if let Some(db) = db {
            self.add_db(db);
        }
    }

    fn at(&self, root: &Path, raw: &str) -> PathBuf {
        let raw = raw
            .trim()
            .trim_matches(['"', '\''])
            .replace('`', "")
            .replace('\\', "/");
        let (first, rest) = raw.split_once('/').unwrap_or((&raw, ""));
        let base = match first.to_ascii_lowercase().as_str() {
            "$env:w2g_home" | "${env:w2g_home}" | "%w2g_home%" | "$w2g_home" | "${w2g_home}" => {
                Some(self.home.clone())
            }
            "$env:localappdata"
            | "${env:localappdata}"
            | "%localappdata%"
            | "$localappdata"
            | "${localappdata}" => env::var_os("LOCALAPPDATA").map(PathBuf::from),
            "$w2g_credentials_dir" | "${w2g_credentials_dir}" => {
                env::var_os("W2G_CREDENTIALS_DIR").map(PathBuf::from)
            }
            "$credentials_directory" | "${credentials_directory}" => {
                env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from)
            }
            "$pwd" => Some(self.cwd.clone()),
            "~" | "$home" | "$env:userprofile" | "%userprofile%" => env::home_dir(),
            _ => None,
        };
        if let Some(dir) = base {
            resolve_path_from_root(&dir, Path::new(rest))
        } else {
            resolve_path_from_root(root, Path::new(&raw))
        }
    }

    pub fn path(&self, raw: &str) -> PathBuf {
        self.at(&self.cwd, raw)
    }

    fn matches(&self, raw: &str, secret: bool, tree: bool) -> bool {
        if raw.is_empty() {
            return false;
        }
        let path = self.path(raw);
        let target = key(&path);
        let glob = target.contains(['*', '?']).then(|| {
            let pattern = regex::escape(&target)
                .replace(r"\*", ".*")
                .replace(r"\?", ".");
            let end = if tree { "(/|$)" } else { "$" };
            regex::Regex::new(&format!("^{pattern}{end}"))
        });
        self.files.iter().any(|(file, kind)| {
            if secret && *kind != Kind::Secret {
                return false;
            }
            let live = key(file);
            if *kind == Kind::Backups && Path::new(&target).starts_with(&live) {
                return true;
            }
            if let Some(pattern) = &glob {
                return pattern.as_ref().map_or(true, |re| {
                    re.is_match(&live)
                        || (*kind == Kind::Database
                            && ["-wal", "-shm", "-journal"]
                                .iter()
                                .any(|ext| re.is_match(&format!("{live}{ext}"))))
                });
            }
            if tree && Path::new(&live).starts_with(&target) {
                return true;
            }
            live == target
                || (*kind == Kind::Database
                    && target.strip_prefix(&live).is_some_and(|suffix| {
                        suffix.starts_with('-')
                            || (suffix.starts_with('.') && !matches!(suffix, ".bak" | ".backup"))
                    }))
        })
    }

    pub fn protected(&self, raw: &str) -> bool {
        self.matches(raw, false, false)
    }
    pub fn secret(&self, raw: &str) -> bool {
        self.matches(raw, true, false)
    }
    pub fn contains_data(&self, raw: &str) -> bool {
        self.matches(raw, false, true)
    }

    // Inspect literal file operands in interpreter code, including paths with spaces.
    pub fn mentions(&self, text: &str, secrets_only: bool) -> bool {
        let check = |p: &str| self.matches(p, secrets_only, false);
        let mut rest = text;
        while let Some(i) = rest.find(['\'', '"']) {
            if let Some((end, value)) = scan_quoted(rest, i) {
                if check(&value) {
                    return true;
                }
                rest = &rest[end..];
            } else {
                break;
            }
        }
        text.split(|c: char| c.is_whitespace() || "()[]{}<>;,'\"=|".contains(c))
            .any(|p| !p.is_empty() && check(p))
    }
}

fn key(path: &Path) -> String {
    let value = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        value.to_lowercase()
    } else {
        value
    }
}
