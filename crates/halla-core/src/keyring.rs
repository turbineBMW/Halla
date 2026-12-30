//! The one place credentials are stored: the system keyring (Secret Service).
use crate::{Credentials, Result};

const ATTRIBUTES: [(&str, &str); 2] = [("application", "dev.turbinebmw.Halla"), ("kind", "google-account")];

pub async fn load() -> Result<Option<Credentials>> {
    let keyring = oo7::Keyring::new().await?;
    keyring.unlock().await?;
    match keyring.search_items(&ATTRIBUTES).await?.first() {
        Some(item) => Ok(Some(serde_json::from_slice(&item.secret().await?)?)),
        None => Ok(None),
    }
}

pub async fn save(credentials: &Credentials) -> Result<()> {
    let keyring = oo7::Keyring::new().await?;
    keyring.unlock().await?;
    keyring.create_item("Halla: Google Keep sign-in", &ATTRIBUTES, serde_json::to_vec(credentials)?, true).await?;
    Ok(())
}

pub async fn clear() -> Result<()> {
    let keyring = oo7::Keyring::new().await?;
    keyring.unlock().await?;
    Ok(keyring.delete(&ATTRIBUTES).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "uses the real keyring; run explicitly with --ignored"]
    async fn round_trip() {
        assert!(load().await.unwrap().is_none(), "signed in already; not touching it");
        save(&Credentials { email: "a@example.com".into(), device_id: "d".into(), master_token: "m".into() }).await.unwrap();
        let loaded = load().await.unwrap().unwrap();
        clear().await.unwrap();
        assert_eq!((loaded.email.as_str(), loaded.master_token.as_str()), ("a@example.com", "m"));
        assert!(load().await.unwrap().is_none());
    }
}
