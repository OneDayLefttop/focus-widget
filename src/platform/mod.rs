pub mod windows;

pub use windows::*;

use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    #[error("Windows 凭据管理器错误：{0}")]
    Windows(String),
}

/// Abstraction over the Windows Credential Manager so tests can use an
/// in-memory store.
pub trait CredentialStore: Send + Sync {
    fn write(&self, target: &str, secret: &str) -> Result<(), CredentialError>;
    fn read(&self, target: &str) -> Result<Option<String>, CredentialError>;
    fn delete(&self, target: &str) -> Result<(), CredentialError>;
}

/// In-memory credential store for unit/integration tests.
#[derive(Default)]
pub struct MemoryCredentialStore {
    entries: Mutex<HashMap<String, String>>,
}

impl MemoryCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn contains(&self, target: &str) -> bool {
        self.entries.lock().unwrap().contains_key(target)
    }
}

impl CredentialStore for MemoryCredentialStore {
    fn write(&self, target: &str, secret: &str) -> Result<(), CredentialError> {
        self.entries
            .lock()
            .unwrap()
            .insert(target.to_string(), secret.to_string());
        Ok(())
    }

    fn read(&self, target: &str) -> Result<Option<String>, CredentialError> {
        Ok(self.entries.lock().unwrap().get(target).cloned())
    }

    fn delete(&self, target: &str) -> Result<(), CredentialError> {
        self.entries.lock().unwrap().remove(target);
        Ok(())
    }
}

/// Shared credential backend used by the application.
pub fn system_credential_store() -> std::sync::Arc<dyn CredentialStore> {
    std::sync::Arc::new(WindowsCredentialStore)
}
