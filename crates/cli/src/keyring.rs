use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Token(String);

impl Token {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Token(<redacted>)")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("cannot use the system keyring: {0}")]
    Keyring(#[from] keyring::Error),
}

pub type SharedStore = Arc<dyn TokenStore + Send + Sync>;

pub trait TokenStore {
    fn get(&self, server: &str) -> Result<Option<Token>, StoreError>;
    fn set(&self, server: &str, token: &Token) -> Result<(), StoreError>;
    fn delete(&self, server: &str) -> Result<(), StoreError>;
}

const SERVICE: &str = "dedoduro";

pub struct SystemKeyring;

impl TokenStore for SystemKeyring {
    fn get(&self, server: &str) -> Result<Option<Token>, StoreError> {
        match keyring::Entry::new(SERVICE, server)?.get_password() {
            Ok(value) => Ok(Some(Token::new(value))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn set(&self, server: &str, token: &Token) -> Result<(), StoreError> {
        Ok(keyring::Entry::new(SERVICE, server)?.set_password(token.expose())?)
    }

    fn delete(&self, server: &str) -> Result<(), StoreError> {
        match keyring::Entry::new(SERVICE, server)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

#[derive(Default)]
pub struct MemoryStore {
    tokens: Mutex<HashMap<String, String>>,
}

impl MemoryStore {
    fn tokens(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl TokenStore for MemoryStore {
    fn get(&self, server: &str) -> Result<Option<Token>, StoreError> {
        Ok(self.tokens().get(server).cloned().map(Token::new))
    }

    fn set(&self, server: &str, token: &Token) -> Result<(), StoreError> {
        self.tokens()
            .insert(server.to_owned(), token.expose().to_owned());
        Ok(())
    }

    fn delete(&self, server: &str) -> Result<(), StoreError> {
        self.tokens().remove(server);
        Ok(())
    }
}
