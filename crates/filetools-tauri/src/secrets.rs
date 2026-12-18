use filetools_core::{FileToolsError, Result, SecretProtector};

#[cfg(any(target_os = "linux", target_os = "macos"))]
const KEYRING_SERVICE: &str = "com.filetools.desktop";
#[cfg(any(target_os = "linux", target_os = "macos"))]
const KEYRING_USER: &str = "managed-credentials-encryption-key-v1";
#[cfg(unix)]
const CIPHERTEXT_HEADER: &[u8; 4] = b"FTS1";
#[cfg(unix)]
const NONCE_LENGTH: usize = 12;

#[derive(Default)]
pub struct PlatformSecretProtector {
    #[cfg(not(windows))]
    key: parking_lot::Mutex<Option<[u8; 32]>>,
}

#[cfg(target_os = "macos")]
const REFERENCE_PREFIX: &str = "macos-keychain-v1:";
#[cfg(target_os = "linux")]
const REFERENCE_PREFIX: &str = "linux-secret-service-v1:";
#[cfg(windows)]
const REFERENCE_PREFIX: &str = "windows-dpapi-v1:";

impl PlatformSecretProtector {
    fn check_reference(reference: &str) -> Result<()> {
        if reference.starts_with(REFERENCE_PREFIX)
            || (cfg!(windows) && reference.starts_with("dpapi:"))
        {
            return Ok(());
        }
        Err(FileToolsError::SecretUnavailable(
            "该凭据由其他系统保护，请在当前系统重新输入并保存。".into(),
        ))
    }
}

impl SecretProtector for PlatformSecretProtector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        crate::DpapiProtector.protect(plaintext)
    }

    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        crate::DpapiProtector.unprotect(ciphertext)
    }

    fn protect_for(&self, reference: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        Self::check_reference(reference)?;
        #[cfg(windows)]
        return self.protect(plaintext);
        #[cfg(unix)]
        encrypt(&encryption_key(&self.key, true)?, reference, plaintext)
    }

    fn unprotect_for(&self, reference: &str, ciphertext: &[u8]) -> Result<Vec<u8>> {
        Self::check_reference(reference)?;
        #[cfg(windows)]
        return self.unprotect(ciphertext);
        #[cfg(unix)]
        decrypt(&encryption_key(&self.key, false)?, reference, ciphertext)
    }
}

#[cfg(unix)]
fn encryption_key(
    cached_key: &parking_lot::Mutex<Option<[u8; 32]>>,
    create_if_missing: bool,
) -> Result<[u8; 32]> {
    use keyring::Entry;
    use ring::rand::SecureRandom;

    let mut slot = cached_key.lock();
    if let Some(key) = *slot {
        return Ok(key);
    }

    let entry = Entry::new(KEYRING_SERVICE, KEYRING_USER).map_err(|error| {
        FileToolsError::SecretUnavailable(format!(
            "cannot open the system credential store: {error}"
        ))
    })?;
    let key = match entry.get_secret() {
        Ok(value) => <[u8; 32]>::try_from(value).map_err(|_| {
            FileToolsError::SecretUnavailable(
                "the FileTools credential encryption key has an invalid length".into(),
            )
        })?,
        Err(keyring::Error::NoEntry) if create_if_missing => {
            let mut generated = [0_u8; 32];
            ring::rand::SystemRandom::new()
                .fill(&mut generated)
                .map_err(|_| {
                    FileToolsError::SecretUnavailable(
                        "the operating system could not create a credential encryption key".into(),
                    )
                })?;
            entry.set_secret(&generated).map_err(|error| {
                FileToolsError::SecretUnavailable(format!(
                    "cannot save the credential encryption key in the system store: {error}"
                ))
            })?;
            generated
        }
        Err(keyring::Error::NoEntry) => {
            return Err(FileToolsError::SecretUnavailable(
                "the credential encryption key is missing from the system store; existing credentials were preserved".into(),
            ));
        }
        Err(error) => {
            return Err(FileToolsError::SecretUnavailable(format!(
                "cannot read the credential encryption key from the system store: {error}"
            )));
        }
    };
    *slot = Some(key);
    Ok(key)
}

#[cfg(unix)]
fn encrypt(key: &[u8; 32], reference: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
    use ring::{
        aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM},
        rand::SecureRandom,
    };

    let encryption_key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).map_err(|_| {
        FileToolsError::SecretUnavailable("credential encryption key is invalid".into())
    })?);
    let mut nonce_bytes = [0_u8; NONCE_LENGTH];
    ring::rand::SystemRandom::new()
        .fill(&mut nonce_bytes)
        .map_err(|_| {
            FileToolsError::SecretUnavailable(
                "the operating system could not create a credential encryption nonce".into(),
            )
        })?;
    let mut ciphertext = plaintext.to_vec();
    encryption_key
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(reference.as_bytes()),
            &mut ciphertext,
        )
        .map_err(|_| {
            FileToolsError::SecretUnavailable("managed credentials could not be encrypted".into())
        })?;

    let mut envelope =
        Vec::with_capacity(CIPHERTEXT_HEADER.len() + nonce_bytes.len() + ciphertext.len());
    envelope.extend_from_slice(CIPHERTEXT_HEADER);
    envelope.extend_from_slice(&nonce_bytes);
    envelope.extend_from_slice(&ciphertext);
    Ok(envelope)
}

#[cfg(unix)]
fn decrypt(key: &[u8; 32], reference: &str, ciphertext: &[u8]) -> Result<Vec<u8>> {
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};

    if ciphertext.len() < CIPHERTEXT_HEADER.len() + NONCE_LENGTH + 16
        || !ciphertext.starts_with(CIPHERTEXT_HEADER)
    {
        return Err(FileToolsError::SecretUnavailable(
            "managed credential ciphertext has an unsupported format".into(),
        ));
    }
    let payload = &ciphertext[CIPHERTEXT_HEADER.len()..];
    let (nonce, encrypted) = payload.split_at(NONCE_LENGTH);
    let nonce: [u8; NONCE_LENGTH] = nonce.try_into().map_err(|_| {
        FileToolsError::SecretUnavailable("managed credential nonce is invalid".into())
    })?;
    let decryption_key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).map_err(|_| {
        FileToolsError::SecretUnavailable("credential encryption key is invalid".into())
    })?);
    let mut plaintext = encrypted.to_vec();
    let decrypted = decryption_key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(reference.as_bytes()),
            &mut plaintext,
        )
        .map_err(|_| {
            FileToolsError::SecretUnavailable(
                "managed credential authentication failed; credentials were left unchanged".into(),
            )
        })?;
    Ok(decrypted.to_vec())
}

#[cfg(all(test, unix))]
mod tests {
    use super::{decrypt, encrypt};

    #[test]
    fn encrypted_credentials_round_trip_and_bind_the_profile_reference() {
        let key = [7_u8; 32];
        let reference = "linux-secret-service-v1:11111111-1111-4111-8111-111111111111";
        let plaintext = br#"{"access_key":"key","secret_key":"secret"}"#;
        let ciphertext = encrypt(&key, reference, plaintext).unwrap();

        assert_ne!(ciphertext, plaintext);
        assert_eq!(decrypt(&key, reference, &ciphertext).unwrap(), plaintext);
        assert!(decrypt(
            &key,
            "linux-secret-service-v1:22222222-2222-4222-8222-222222222222",
            &ciphertext
        )
        .is_err());
    }

    #[test]
    fn corrupted_ciphertext_is_rejected() {
        let key = [9_u8; 32];
        let reference = "macos-keychain-v1:11111111-1111-4111-8111-111111111111";
        let mut ciphertext = encrypt(&key, reference, b"credentials").unwrap();
        *ciphertext.last_mut().unwrap() ^= 1;

        assert!(decrypt(&key, reference, &ciphertext).is_err());
    }
}
