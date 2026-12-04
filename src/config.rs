use anyhow::{Context, Result, ensure};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Driver {
    #[default]
    Mysql,
    Redis,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    pub driver: Driver,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub database: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub seeds: Vec<String>,
    pub read_only: bool,
    pub tls: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password_env: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<Password>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<PathBuf>,
}

impl Profile {
    pub fn cluster(&self) -> bool {
        self.driver == Driver::Redis && !self.seeds.is_empty()
    }

    pub fn host(&self) -> &str {
        if self.host.is_empty() {
            "127.0.0.1"
        } else {
            &self.host
        }
    }

    pub fn port(&self) -> u16 {
        self.port.unwrap_or(match self.driver {
            Driver::Mysql => 3306,
            Driver::Redis => 6379,
        })
    }

    fn validate(&self) -> Result<()> {
        ensure!(!self.name.trim().is_empty(), "连接名称不能为空");
        ensure!(self.port() != 0, "端口必须在 1–65535");
        ensure!(
            self.driver == Driver::Redis || self.seeds.is_empty(),
            "仅 Redis 支持种子节点"
        );
        if self.cluster() {
            ensure!(
                self.database.is_empty() || self.database == "0",
                "Redis 集群仅支持 DB 0"
            );
            for node in &self.seeds {
                seed_address(node).with_context(|| format!("种子节点无效 {node}"))?;
            }
        } else if self.driver == Driver::Redis && !self.database.is_empty() {
            self.database
                .parse::<u32>()
                .context("Redis 库编号必须是非负整数")?;
        }
        let password_sources = [
            self.password.is_some(),
            self.password_env.is_some(),
            self.credential_ref.is_some(),
        ];
        ensure!(
            password_sources.into_iter().filter(|&set| set).count() <= 1,
            "每个连接只能设置一种密码来源"
        );
        Ok(())
    }
}

pub fn seed_address(node: &str) -> Result<(&str, u16)> {
    let (host, port) = node.rsplit_once(':').context("需要 host:port")?;
    let host = host.trim();
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    ensure!(
        !host.is_empty() && !host.chars().any(char::is_whitespace),
        "主机名无效"
    );
    let port = port.parse::<u16>().context("端口必须在 1–65535")?;
    ensure!(port != 0, "端口必须在 1–65535");
    Ok((host, port))
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub connections: Vec<Profile>,
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        let mut names = HashSet::new();
        let mut credentials = HashSet::new();
        for profile in &self.connections {
            profile
                .validate()
                .with_context(|| format!("连接 {}", profile.name))?;
            ensure!(
                names.insert(profile.name.as_str()),
                "重复的连接名称 {}",
                profile.name
            );
            if let Some(reference) = &profile.credential_ref {
                ensure!(
                    !reference.is_empty() && credentials.insert(reference.as_str()),
                    "连接 {} 的凭据引用重复或为空",
                    profile.name
                );
            }
        }
        Ok(())
    }
}

pub fn parse(source: &str) -> Result<Config> {
    let config: Config = toml::from_str(source).map_err(|error| {
        let location = error
            .span()
            .and_then(|span| source.get(..span.start))
            .map(|before| {
                let line = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
                let column = before
                    .rsplit('\n')
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .count()
                    + 1;
                format!("第 {line} 行，第 {column} 列 · ")
            })
            .unwrap_or_default();
        anyhow::anyhow!("{location}{}", error.message())
    })?;
    config.validate()?;
    Ok(config)
}

pub fn default_path() -> Result<PathBuf> {
    Ok(ProjectDirs::from("", "", "dbstride")
        .context("找不到用户配置目录")?
        .config_dir()
        .join("connections.toml"))
}

pub fn load(path: &Path) -> Result<Config> {
    match fs::read_to_string(path) {
        Ok(source) => {
            parse(&Zeroizing::new(source)).with_context(|| format!("配置文件 {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(error).with_context(|| format!("读取 {}", path.display())),
    }
}

pub fn save(path: &Path, config: &Config) -> Result<()> {
    config.validate()?;
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(directory)?;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o600));
    }
    let mut file = builder.tempfile_in(directory)?;
    let source = Zeroizing::new(toml::to_string_pretty(config)?);
    file.write_all(source.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)
        .with_context(|| format!("保存 {}", path.display()))?;
    Ok(())
}

pub fn lock(path: &Path) -> Result<fs::File> {
    let mut name = path
        .file_name()
        .context("配置路径必须是文件")?
        .to_os_string();
    name.push(".lock");
    let lock_path = path.with_file_name(name);
    if let Some(parent) = lock_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock.try_lock()
        .context("配置正在被另一个 DBStride 进程保存")?;
    Ok(lock)
}

pub type Password = Zeroizing<String>;

pub fn password(profile: &Profile) -> Result<Option<Password>> {
    if let Some(password) = &profile.password {
        return Ok(Some(password.clone()));
    }
    if let Some(name) = &profile.password_env {
        return Ok(Some(Zeroizing::new(
            std::env::var(name).with_context(|| format!("未设置密码环境变量 {name}"))?,
        )));
    }
    if let Some(reference) = &profile.credential_ref {
        return Ok(Some(Zeroizing::new(
            entry(reference)?
                .get_password()
                .context("无法读取系统凭据，请输入本次会话密码")?,
        )));
    }
    Ok(None)
}

fn entry(reference: &str) -> Result<keyring::Entry> {
    Ok(keyring::Entry::new("dbstride", reference)?)
}

pub fn clear_password(reference: &str) -> Result<()> {
    match entry(reference)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error).context("无法清除系统凭据"),
    }
}
