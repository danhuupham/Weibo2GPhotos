use serde::{Deserialize, Serialize};
use w2g_core::config_profiles::AlbumOverrides;
use w2g_weibo::find_uid::DEFAULT_FIND_UID_LIMIT;

const fn default_find_uid_limit() -> usize {
    DEFAULT_FIND_UID_LIMIT
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlbumConfigDto {
    pub name: String,
    #[serde(default)]
    pub han: Option<String>,
    pub uids: Vec<String>,
    #[serde(default)]
    pub overrides: AlbumOverrides,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigViewDto {
    pub config_path: String,
    #[serde(default)]
    pub error: Option<String>,
    pub albums: Vec<AlbumConfigDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlbumUpsertReq {
    #[serde(default)]
    pub original_name: Option<String>,
    pub name: String,
    #[serde(default)]
    pub han: Option<String>,
    pub uids: Vec<String>,
    #[serde(default)]
    pub overrides: AlbumOverrides,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumDeleteReq {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindUidReq {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub uid: Option<String>,
    #[serde(default)]
    pub org_only: bool,
    #[serde(default = "default_find_uid_limit")]
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindUidUserDto {
    pub uid: String,
    pub screen_name: String,
    pub followers_count: u64,
    pub following: bool,
    pub verification: String,
    pub verified_reason: String,
    pub description: String,
    #[serde(default)]
    pub album: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindUidErrorDto {
    pub target: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FindUidRespDto {
    #[serde(default)]
    pub users: Vec<FindUidUserDto>,
    #[serde(default)]
    pub errors: Vec<FindUidErrorDto>,
}
