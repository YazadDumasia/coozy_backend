use std::{
    sync::Arc,
    time::{SystemTime, SystemTimeError, UNIX_EPOCH},
};

use argon2::{
    Algorithm, Argon2, Params, Version,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng},
};
use jsonwebtoken::{
    Algorithm as JwtAlgorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Semaphore;
use uuid::Uuid;

const ARGON_MEMORY_KIB: u32 = 64 * 1024;
const ARGON_ITERATIONS: u32 = 3;
const ARGON_LANES: u32 = 1;
const MIN_ARGON_MEMORY_KIB: u32 = 19_456;
const MAX_ARGON_MEMORY_KIB: u32 = 262_144;
const MAX_ARGON_ITERATIONS: u32 = 10;
const MAX_CONCURRENT_HASHES: usize = 16;

#[derive(Debug, Error)]
pub enum CredentialError {
    #[error("password hashing or verification failed: {0}")]
    PasswordHash(String),
    #[error("Argon2id parameters are invalid")]
    ArgonParameters,
    #[error("JWT encoding or verification failed")]
    Token(#[from] jsonwebtoken::errors::Error),
    #[error("JWT signing secret must contain at least 32 bytes")]
    WeakSigningSecret,
    #[error("system clock is before the Unix epoch")]
    Clock(#[from] SystemTimeError),
    #[error("access-token expiration timestamp overflowed")]
    ExpirationOverflow,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccessClaims {
    pub sub: Uuid,
    pub cafe_id: Uuid,
    pub session_id: Uuid,
    pub exp: u64,
    pub iat: u64,
    pub iss: String,
    pub aud: String,
    pub jti: Uuid,
}

pub struct TokenService {
    signing_secret: Vec<u8>,
    issuer: String,
    audience: String,
    access_ttl_seconds: u64,
}

impl TokenService {
    pub fn new(
        signing_secret: &[u8],
        issuer: impl Into<String>,
        audience: impl Into<String>,
        access_ttl_seconds: u64,
    ) -> Result<Self, CredentialError> {
        if signing_secret.len() < 32 {
            return Err(CredentialError::WeakSigningSecret);
        }
        Ok(Self {
            signing_secret: signing_secret.to_vec(),
            issuer: issuer.into(),
            audience: audience.into(),
            access_ttl_seconds,
        })
    }

    pub fn issue_access_token(
        &self,
        user_id: Uuid,
        cafe_id: Uuid,
        session_id: Uuid,
    ) -> Result<(String, u64), CredentialError> {
        let issued_at = unix_timestamp()?;
        let expires_at = issued_at
            .checked_add(self.access_ttl_seconds)
            .ok_or(CredentialError::ExpirationOverflow)?;
        let claims = AccessClaims {
            sub: user_id,
            cafe_id,
            session_id,
            exp: expires_at,
            iat: issued_at,
            iss: self.issuer.clone(),
            aud: self.audience.clone(),
            jti: Uuid::new_v4(),
        };
        let token = encode(
            &Header::new(JwtAlgorithm::HS256),
            &claims,
            &EncodingKey::from_secret(&self.signing_secret),
        )?;
        Ok((token, self.access_ttl_seconds))
    }

    pub fn verify_access_token(&self, token: &str) -> Result<AccessClaims, CredentialError> {
        let mut validation = Validation::new(JwtAlgorithm::HS256);
        validation.set_issuer(&[self.issuer.as_str()]);
        validation.set_audience(&[self.audience.as_str()]);
        validation.validate_exp = true;
        let claims = decode::<AccessClaims>(
            token,
            &DecodingKey::from_secret(&self.signing_secret),
            &validation,
        )?;
        Ok(claims.claims)
    }
}

fn build_argon2(memory_kib: u32, iterations: u32) -> Result<Argon2<'static>, CredentialError> {
    if !(MIN_ARGON_MEMORY_KIB..=MAX_ARGON_MEMORY_KIB).contains(&memory_kib)
        || !(1..=MAX_ARGON_ITERATIONS).contains(&iterations)
    {
        return Err(CredentialError::ArgonParameters);
    }
    let params = Params::new(memory_kib, iterations, ARGON_LANES, None)
        .map_err(|_| CredentialError::ArgonParameters)?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

#[derive(Clone)]
pub struct PasswordService {
    memory_kib: u32,
    iterations: u32,
    semaphore: Arc<Semaphore>,
}

impl PasswordService {
    pub fn new(
        memory_kib: u32,
        iterations: u32,
        max_concurrent: usize,
    ) -> Result<Self, CredentialError> {
        build_argon2(memory_kib, iterations)?;
        if !(1..=MAX_CONCURRENT_HASHES).contains(&max_concurrent) {
            return Err(CredentialError::ArgonParameters);
        }
        Ok(Self {
            memory_kib,
            iterations,
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
        })
    }

    pub async fn hash_password_async(&self, password: String) -> Result<String, CredentialError> {
        let _permit =
            self.semaphore.clone().acquire_owned().await.map_err(|_| {
                CredentialError::PasswordHash("password semaphore closed".to_owned())
            })?;
        let memory_kib = self.memory_kib;
        let iterations = self.iterations;
        tokio::task::spawn_blocking(move || {
            let argon2 = build_argon2(memory_kib, iterations)?;
            let salt = SaltString::generate(&mut OsRng);
            argon2
                .hash_password(password.as_bytes(), &salt)
                .map(|hash| hash.to_string())
                .map_err(|error| CredentialError::PasswordHash(error.to_string()))
        })
        .await
        .map_err(|error| CredentialError::PasswordHash(error.to_string()))?
    }

    pub async fn verify_password_async(
        &self,
        password: String,
        password_hash: String,
    ) -> Result<bool, CredentialError> {
        let _permit =
            self.semaphore.clone().acquire_owned().await.map_err(|_| {
                CredentialError::PasswordHash("password semaphore closed".to_owned())
            })?;
        let memory_kib = self.memory_kib;
        let iterations = self.iterations;
        tokio::task::spawn_blocking(move || {
            let parsed_hash = PasswordHash::new(&password_hash)
                .map_err(|error| CredentialError::PasswordHash(error.to_string()))?;
            let argon2 = build_argon2(memory_kib, iterations)?;
            match argon2.verify_password(password.as_bytes(), &parsed_hash) {
                Ok(()) => Ok(true),
                Err(argon2::password_hash::Error::Password) => Ok(false),
                Err(error) => Err(CredentialError::PasswordHash(error.to_string())),
            }
        })
        .await
        .map_err(|error| CredentialError::PasswordHash(error.to_string()))?
    }
}

pub fn hash_password(password: &str) -> Result<String, CredentialError> {
    let argon2 = build_argon2(ARGON_MEMORY_KIB, ARGON_ITERATIONS)?;
    let salt = SaltString::generate(&mut OsRng);
    argon2
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| CredentialError::PasswordHash(error.to_string()))
}

pub fn verify_password(password: &str, password_hash: &str) -> Result<bool, CredentialError> {
    let parsed_hash = PasswordHash::new(password_hash)
        .map_err(|error| CredentialError::PasswordHash(error.to_string()))?;
    let argon2 = build_argon2(ARGON_MEMORY_KIB, ARGON_ITERATIONS)?;
    match argon2.verify_password(password.as_bytes(), &parsed_hash) {
        Ok(()) => Ok(true),
        Err(argon2::password_hash::Error::Password) => Ok(false),
        Err(error) => Err(CredentialError::PasswordHash(error.to_string())),
    }
}

pub fn generate_refresh_token() -> String {
    Uuid::new_v4().to_string()
}

pub fn hash_refresh_token(refresh_token: &str) -> [u8; 32] {
    Sha256::digest(refresh_token.as_bytes()).into()
}

fn unix_timestamp() -> Result<u64, CredentialError> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{
        CredentialError, PasswordService, TokenService, generate_refresh_token, hash_password,
        hash_refresh_token, verify_password,
    };

    #[test]
    fn argon2id_password_hash_verifies_and_rejects_wrong_password() {
        let encoded_hash =
            hash_password("Correct Horse Battery Staple!").expect("password hash should succeed");
        assert!(encoded_hash.starts_with("$argon2id$v=19$m=65536,t=3,p=1$"));
        assert!(
            verify_password("Correct Horse Battery Staple!", &encoded_hash)
                .expect("valid hash should verify")
        );
        assert!(
            !verify_password("incorrect password", &encoded_hash)
                .expect("wrong password is a normal negative result")
        );
    }

    #[test]
    fn access_tokens_validate_signature_issuer_audience_and_expiration() {
        let service = TokenService::new(
            b"development-only-test-secret-at-least-32-bytes",
            "coozy-test",
            "coozy-client-test",
            900,
        )
        .expect("test secret has sufficient entropy");
        let user_id = Uuid::new_v4();
        let cafe_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let (token, ttl) = service
            .issue_access_token(user_id, cafe_id, session_id)
            .expect("access token should be issued");
        let claims = service
            .verify_access_token(&token)
            .expect("issued token should validate");

        assert_eq!(ttl, 900);
        assert_eq!(claims.sub, user_id);
        assert_eq!(claims.cafe_id, cafe_id);
        assert_eq!(claims.session_id, session_id);
        assert!(claims.exp > claims.iat);
    }

    #[test]
    fn weak_jwt_secret_is_rejected() {
        assert!(matches!(
            TokenService::new(b"too-short", "issuer", "audience", 900),
            Err(CredentialError::WeakSigningSecret)
        ));
    }

    #[test]
    fn refresh_tokens_are_random_and_only_stored_as_hashes() {
        let first = generate_refresh_token();
        let second = generate_refresh_token();
        assert_ne!(first, second);
        assert_eq!(hash_refresh_token(&first).len(), 32);
        assert_ne!(hash_refresh_token(&first), hash_refresh_token(&second));
    }

    #[tokio::test]
    async fn low_resource_params_hash_and_verify_legacy_64mib_hash() {
        let legacy_hash =
            hash_password("Correct Horse Battery Staple!").expect("legacy hash should succeed");
        let service =
            PasswordService::new(19_456, 2, 1).expect("low-resource params should be valid");
        let low_hash = service
            .hash_password_async("Low Ram Password!".to_owned())
            .await
            .expect("low-resource hash should succeed");
        assert!(low_hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
        assert!(
            service
                .verify_password_async("Low Ram Password!".to_owned(), low_hash)
                .await
                .expect("low-resource hash should verify")
        );
        assert!(
            service
                .verify_password_async("Correct Horse Battery Staple!".to_owned(), legacy_hash)
                .await
                .expect("legacy 64MiB hash should verify")
        );
    }

    #[test]
    fn password_service_rejects_out_of_bounds_params() {
        assert!(matches!(
            PasswordService::new(16_384, 2, 1),
            Err(CredentialError::ArgonParameters)
        ));
        assert!(matches!(
            PasswordService::new(19_456, 0, 1),
            Err(CredentialError::ArgonParameters)
        ));
        assert!(matches!(
            PasswordService::new(19_456, 2, 0),
            Err(CredentialError::ArgonParameters)
        ));
    }

    #[tokio::test]
    async fn password_service_bounds_concurrency() {
        let service =
            PasswordService::new(19_456, 2, 1).expect("low-resource params should be valid");
        let hash = service
            .hash_password_async("Concurrent Check!".to_owned())
            .await
            .expect("hash should succeed");
        let s1 = service.clone();
        let h1 = hash.clone();
        let t1 = tokio::spawn(async move {
            s1.verify_password_async("Concurrent Check!".to_owned(), h1)
                .await
                .expect("verify 1 should succeed")
        });
        let s2 = service.clone();
        let t2 = tokio::spawn(async move {
            s2.verify_password_async("Wrong!".to_owned(), hash)
                .await
                .expect("verify 2 should succeed")
        });
        assert!(t1.await.expect("task 1 joined"));
        assert!(!t2.await.expect("task 2 joined"));
    }
}
