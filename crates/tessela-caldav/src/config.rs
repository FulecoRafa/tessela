use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs::write_atomic;

/// A saved CalDAV account. Never carries a password -- that lives in the OS
/// vault, looked up by `id` through [`Credentials`].
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Account {
    pub id: String,
    #[serde(rename = "serverUrl")]
    pub server_url: String,
    pub username: String,
}

/// A folder opted into sync against one calendar of one account. `folder_path`
/// is a canonical absolute path (see `fs::to_canon`); the corresponding
/// `.fuchico-sync.json` sidecar lives inside that folder.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FolderLink {
    #[serde(rename = "accountId")]
    pub account_id: String,
    #[serde(rename = "calendarHref")]
    pub calendar_href: String,
    #[serde(rename = "calendarDisplayName")]
    pub calendar_display_name: String,
    #[serde(rename = "folderPath")]
    pub folder_path: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Config {
    #[serde(default)]
    pub accounts: Vec<Account>,
    #[serde(default)]
    pub links: Vec<FolderLink>,
}

fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join("caldav").join("config.json")
}

/// `data_dir` is the app's data directory; the config is `caldav/config.json` in it.
pub fn load(data_dir: &Path) -> Result<Config, String> {
    let path = config_path(data_dir);
    match std::fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str(&raw)
            .map_err(|e| format!("corrupt caldav config at {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(format!("failed to read {}: {e}", path.display())),
    }
}

pub fn save(data_dir: &Path, config: &Config) -> Result<(), String> {
    let path = config_path(data_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_vec_pretty(config).map_err(|e| e.to_string())?;
    write_atomic(&path, &json).map_err(|e| format!("failed to write {}: {e}", path.display()))
}

/// Where an account's password is kept, by account id: the app's keyring when
/// it runs alone, `provider:secrets` under Tessela. Never the config file.
pub trait Credentials: Send + Sync {
    fn load(&self, account_id: &str) -> Result<String, String>;
    fn save(&self, account_id: &str, password: &str) -> Result<(), String>;
    /// A missing password is not an error: removing an account whose
    /// password is already gone must still remove the account.
    fn delete(&self, account_id: &str) -> Result<(), String>;
}

/// Passwords kept in this process only: for tests, and for a caller that
/// would rather ask each time than keep one.
#[derive(Default)]
pub struct InMemory(std::sync::Mutex<std::collections::HashMap<String, String>>);

impl Credentials for InMemory {
    fn load(&self, account_id: &str) -> Result<String, String> {
        self.0.lock().unwrap().get(account_id).cloned().ok_or_else(|| format!("no password for account {account_id}"))
    }

    fn save(&self, account_id: &str, password: &str) -> Result<(), String> {
        self.0.lock().unwrap().insert(account_id.to_string(), password.to_string());
        Ok(())
    }

    fn delete(&self, account_id: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(account_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_account(id: &str) -> Account {
        Account {
            id: id.to_string(),
            server_url: "https://caldav.icloud.com".to_string(),
            username: "user@example.com".to_string(),
        }
    }

    fn sample_link(account_id: &str) -> FolderLink {
        FolderLink {
            account_id: account_id.to_string(),
            calendar_href: "https://caldav.icloud.com/123/calendars/home/".to_string(),
            calendar_display_name: "Reminders".to_string(),
            folder_path: "/Users/x/notes".to_string(),
        }
    }

    #[test]
    fn config_round_trips_through_serde() {
        let mut config = Config::default();
        config.accounts.push(sample_account("acct-1"));
        config.links.push(sample_link("acct-1"));

        let json = serde_json::to_string(&config).unwrap();
        let parsed: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.accounts.len(), 1);
        assert_eq!(parsed.accounts[0].id, "acct-1");
        assert_eq!(parsed.links.len(), 1);
        assert_eq!(parsed.links[0].calendar_display_name, "Reminders");
    }

    #[test]
    fn config_never_serializes_a_password_field() {
        let mut config = Config::default();
        config.accounts.push(sample_account("acct-1"));
        let json = serde_json::to_string(&config).unwrap();
        assert!(!json.to_lowercase().contains("password"));
    }

    #[test]
    fn empty_config_deserializes_from_missing_fields() {
        let parsed: Config = serde_json::from_str("{}").unwrap();
        assert!(parsed.accounts.is_empty());
        assert!(parsed.links.is_empty());
    }
}
