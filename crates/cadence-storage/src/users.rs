//! Dashboard accounts, roles and sessions.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use base64::Engine;
use cadence_core::{Actor, Error, PermissionSet, Result, Role, UserAccount, ROLE_ADMIN};
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::{now_rfc3339, parse_time, Storage};

/// Session lifetime (sliding).
pub const SESSION_TTL_DAYS: i64 = 7;
///argon2id hash parameters are the crate defaults (m=19 MiB, t=2, p=1).
fn map_sql(e: sqlx::Error) -> Error {
    Error::Storage(e.to_string())
}

/// Hash a password with Argon2id (random salt).
pub fn hash_password(password: &str) -> Result<String> {
    if password.len() < 8 {
        return Err(Error::InvalidInput(
            "password must be at least 8 characters".into(),
        ));
    }
    let salt = SaltString::generate(&mut rand::thread_rng());
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| Error::Internal(format!("password hashing failed: {e}")))
}

/// Constant-time password verification.
pub fn verify_password(password: &str, hash: &str) -> Result<bool> {
    let parsed = PasswordHash::new(hash)
        .map_err(|_| Error::Internal("stored password hash is malformed".into()))?;
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

/// A live dashboard session.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub token: String,
    pub csrf_token: String,
    pub user: UserAccount,
    pub expires_at: DateTime<Utc>,
}

fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn row_to_user(row: &sqlx::sqlite::SqliteRow) -> Result<UserAccount> {
    let enabled: i64 = row.try_get("enabled").map_err(map_sql)?;
    let last_login: Option<String> = row.try_get("last_login_at").map_err(map_sql)?;
    Ok(UserAccount {
        id: row.try_get("id").map_err(map_sql)?,
        username: row.try_get("username").map_err(map_sql)?,
        password_hash: row.try_get("password_hash").map_err(map_sql)?,
        role_id: row.try_get("role_id").map_err(map_sql)?,
        enabled: enabled != 0,
        created_at: parse_time(&row.try_get::<String, _>("created_at").map_err(map_sql)?),
        last_login_at: last_login.as_deref().map(parse_time),
    })
}

fn row_to_role(row: &sqlx::sqlite::SqliteRow) -> Result<Role> {
    let permissions: String = row.try_get("permissions").map_err(map_sql)?;
    let groups: String = row.try_get("ts_server_groups").map_err(map_sql)?;
    let uids: String = row.try_get("ts_unique_ids").map_err(map_sql)?;
    let built_in: i64 = row.try_get("built_in").map_err(map_sql)?;
    let default: i64 = row.try_get("default_for_unknown").map_err(map_sql)?;
    Ok(Role {
        id: row.try_get("id").map_err(map_sql)?,
        name: row.try_get("name").map_err(map_sql)?,
        description: row.try_get("description").map_err(map_sql)?,
        permissions: serde_json::from_str::<Vec<String>>(&permissions)
            .map(|names| PermissionSet::from_names(&names))
            .unwrap_or_default(),
        ts_server_groups: serde_json::from_str(&groups).unwrap_or_default(),
        ts_unique_ids: serde_json::from_str(&uids).unwrap_or_default(),
        built_in: built_in != 0,
        default_for_unknown: default != 0,
    })
}

impl Storage {
    // ----- roles -----------------------------------------------------------

    pub async fn list_roles(&self) -> Result<Vec<Role>> {
        let rows = sqlx::query("SELECT * FROM roles ORDER BY built_in DESC, id")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sql)?;
        rows.iter().map(row_to_role).collect()
    }

    pub async fn get_role(&self, id: &str) -> Result<Role> {
        let row = sqlx::query("SELECT * FROM roles WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sql)?;
        row.as_ref()
            .map(row_to_role)
            .transpose()?
            .ok_or_else(|| Error::NotFound(format!("role {id}")))
    }

    /// Create or update a role. Built-in roles keep their id and name.
    pub async fn save_role(&self, role: &Role) -> Result<()> {
        if role.id.trim().is_empty() || role.name.trim().is_empty() {
            return Err(Error::InvalidInput("role needs an id and a name".into()));
        }
        let permissions = serde_json::to_string(&role.permissions.names())
            .map_err(|e| Error::Internal(e.to_string()))?;
        let groups = serde_json::to_string(&role.ts_server_groups)
            .map_err(|e| Error::Internal(e.to_string()))?;
        let uids = serde_json::to_string(&role.ts_unique_ids)
            .map_err(|e| Error::Internal(e.to_string()))?;
        if role.default_for_unknown {
            sqlx::query("UPDATE roles SET default_for_unknown = 0")
                .execute(&self.pool)
                .await
                .map_err(map_sql)?;
        }
        let existing = sqlx::query("SELECT id FROM roles WHERE id = ?1")
            .bind(&role.id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sql)?;
        if existing.is_some() {
            sqlx::query(
                "UPDATE roles SET name = ?2, description = ?3, permissions = ?4, ts_server_groups = ?5, ts_unique_ids = ?6, default_for_unknown = ?7 WHERE id = ?1",
            )
            .bind(&role.id)
            .bind(&role.name)
            .bind(&role.description)
            .bind(permissions)
            .bind(groups)
            .bind(uids)
            .bind(role.default_for_unknown)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        } else {
            sqlx::query(
                "INSERT INTO roles (id, name, description, permissions, ts_server_groups, ts_unique_ids, built_in, default_for_unknown) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .bind(&role.id)
            .bind(&role.name)
            .bind(&role.description)
            .bind(permissions)
            .bind(groups)
            .bind(uids)
            .bind(role.built_in)
            .bind(role.default_for_unknown)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        }
        Ok(())
    }

    pub async fn delete_role(&self, id: &str) -> Result<()> {
        let role = self.get_role(id).await?;
        if role.built_in {
            return Err(Error::Conflict("built-in roles cannot be deleted".into()));
        }
        let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role_id = ?1")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .map_err(map_sql)?;
        if users > 0 {
            return Err(Error::Conflict(format!(
                "{users} user(s) still use this role"
            )));
        }
        sqlx::query("DELETE FROM roles WHERE id = ?1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    // ----- users -----------------------------------------------------------

    pub async fn count_users(&self) -> Result<i64> {
        sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await
            .map_err(map_sql)
    }

    pub async fn list_users(&self) -> Result<Vec<UserAccount>> {
        let rows = sqlx::query("SELECT * FROM users ORDER BY id")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sql)?;
        rows.iter().map(row_to_user).collect()
    }

    pub async fn get_user(&self, id: i64) -> Result<UserAccount> {
        let row = sqlx::query("SELECT * FROM users WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sql)?;
        row.as_ref()
            .map(row_to_user)
            .transpose()?
            .ok_or_else(|| Error::NotFound(format!("user {id}")))
    }

    pub async fn find_user_by_name(&self, username: &str) -> Result<Option<UserAccount>> {
        let row = sqlx::query("SELECT * FROM users WHERE username = ?1 COLLATE NOCASE")
            .bind(username)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sql)?;
        row.as_ref().map(row_to_user).transpose()
    }

    /// Create a user; returns the new id.
    pub async fn create_user(&self, username: &str, password: &str, role_id: &str) -> Result<i64> {
        let username = username.trim();
        if username.len() < 2
            || username.len() > 32
            || !username
                .chars()
                .all(|c| c.is_alphanumeric() || "._-@ ".contains(c))
        {
            return Err(Error::InvalidInput(
                "user name must be 2-32 letters, digits or . _ - @".into(),
            ));
        }
        self.get_role(role_id).await?;
        let hash = hash_password(password)?;
        let now = now_rfc3339();
        let rec = sqlx::query("INSERT INTO users (username, password_hash, role_id, enabled, created_at) VALUES (?1, ?2, ?3, 1, ?4)")
            .bind(username)
            .bind(hash)
            .bind(role_id)
            .bind(&now)
            .execute(&self.pool)
            .await
            .map_err(|e| match e {
                sqlx::Error::Database(db) if db.is_unique_violation() => Error::Conflict(format!("user `{username}` already exists")),
                other => map_sql(other),
            })?;
        Ok(rec.last_insert_rowid())
    }

    pub async fn update_user(
        &self,
        id: i64,
        role_id: Option<&str>,
        enabled: Option<bool>,
        password: Option<&str>,
    ) -> Result<()> {
        let user = self.get_user(id).await?;
        if let Some(role) = role_id {
            self.get_role(role).await?;
            sqlx::query("UPDATE users SET role_id = ?2 WHERE id = ?1")
                .bind(id)
                .bind(role)
                .execute(&self.pool)
                .await
                .map_err(map_sql)?;
        }
        if let Some(enabled) = enabled {
            if !enabled && user.role_id == ROLE_ADMIN && self.count_admins().await? <= 1 {
                return Err(Error::Conflict(
                    "the last administrator cannot be disabled".into(),
                ));
            }
            sqlx::query("UPDATE users SET enabled = ?2 WHERE id = ?1")
                .bind(id)
                .bind(enabled)
                .execute(&self.pool)
                .await
                .map_err(map_sql)?;
        }
        if let Some(password) = password {
            let hash = hash_password(password)?;
            sqlx::query("UPDATE users SET password_hash = ?2 WHERE id = ?1")
                .bind(id)
                .bind(hash)
                .execute(&self.pool)
                .await
                .map_err(map_sql)?;
            self.delete_sessions_of_user(id).await?;
        }
        Ok(())
    }

    async fn count_admins(&self) -> Result<i64> {
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role_id = ?1 AND enabled = 1")
            .bind(ROLE_ADMIN)
            .fetch_one(&self.pool)
            .await
            .map_err(map_sql)
    }

    pub async fn delete_user(&self, id: i64) -> Result<()> {
        let user = self.get_user(id).await?;
        if user.role_id == ROLE_ADMIN && self.count_admins().await? <= 1 {
            return Err(Error::Conflict(
                "the last administrator cannot be deleted".into(),
            ));
        }
        sqlx::query("DELETE FROM users WHERE id = ?1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    // ----- sessions --------------------------------------------------------

    /// Verify credentials and create a session.
    pub async fn login(&self, username: &str, password: &str, remote: &str) -> Result<Session> {
        let user = self
            .find_user_by_name(username)
            .await?
            .ok_or(Error::Unauthenticated)?;
        if !user.enabled || !verify_password(password, &user.password_hash)? {
            return Err(Error::Unauthenticated);
        }
        let now = Utc::now();
        let token = random_token(32);
        let csrf = random_token(24);
        let expires = now + Duration::days(SESSION_TTL_DAYS);
        sqlx::query("INSERT INTO sessions (token_hash, user_id, csrf_token, created_at, last_seen_at, expires_at, remote) VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6)")
            .bind(token_hash(&token))
            .bind(user.id)
            .bind(&csrf)
            .bind(now.to_rfc3339())
            .bind(expires.to_rfc3339())
            .bind(remote)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        sqlx::query("UPDATE users SET last_login_at = ?2 WHERE id = ?1")
            .bind(user.id)
            .bind(now_rfc3339())
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        let _ = self.delete_expired_sessions().await;
        Ok(Session {
            token,
            csrf_token: csrf,
            user,
            expires_at: expires,
        })
    }

    /// Look up a session by its raw token and refresh its expiry.
    pub async fn session_for_token(&self, token: &str) -> Result<Option<Session>> {
        if token.len() < 20 {
            return Ok(None);
        }
        let row = sqlx::query("SELECT s.token_hash, s.csrf_token, s.expires_at, u.* FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token_hash = ?1 AND u.enabled = 1")
            .bind(token_hash(token))
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sql)?;
        let Some(row) = row else { return Ok(None) };
        let expires: String = row.try_get("expires_at").map_err(map_sql)?;
        let mut expires_at = parse_time(&expires);
        if expires_at < Utc::now() {
            sqlx::query("DELETE FROM sessions WHERE token_hash = ?1")
                .bind(token_hash(token))
                .execute(&self.pool)
                .await
                .map_err(map_sql)?;
            return Ok(None);
        }
        // Slide the window once per hour to avoid a write on every request.
        let now = Utc::now();
        if expires_at - now < Duration::days(SESSION_TTL_DAYS - 1) {
            expires_at = now + Duration::days(SESSION_TTL_DAYS);
            sqlx::query(
                "UPDATE sessions SET expires_at = ?2, last_seen_at = ?3 WHERE token_hash = ?1",
            )
            .bind(token_hash(token))
            .bind(expires_at.to_rfc3339())
            .bind(now.to_rfc3339())
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        }
        Ok(Some(Session {
            token: token.to_string(),
            csrf_token: row.try_get("csrf_token").map_err(map_sql)?,
            user: row_to_user(&row)?,
            expires_at,
        }))
    }

    pub async fn delete_session(&self, token: &str) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE token_hash = ?1")
            .bind(token_hash(token))
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    pub async fn delete_sessions_of_user(&self, user_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE user_id = ?1")
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    pub async fn delete_expired_sessions(&self) -> Result<u64> {
        let res = sqlx::query("DELETE FROM sessions WHERE expires_at < ?1")
            .bind(now_rfc3339())
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(res.rows_affected())
    }

    /// Build the permission [`Actor`] for a stored session.
    pub async fn actor_for_session(&self, session: &Session) -> Result<Actor> {
        let role = self.get_role(&session.user.role_id).await?;
        Ok(Actor::dashboard(&session.user, &role))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn password_hash_and_verify() {
        let hash = hash_password("correct horse battery").unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery", &hash).unwrap());
        assert!(!verify_password("wrong", &hash).unwrap());
        assert!(hash_password("short").is_err());
    }

    #[tokio::test]
    async fn users_roles_and_sessions() {
        let storage = Storage::open_in_memory().await.unwrap();
        let id = storage
            .create_user("admin", "correct horse battery", ROLE_ADMIN)
            .await
            .unwrap();
        assert!(storage
            .create_user("admin", "another-pass-123", ROLE_ADMIN)
            .await
            .is_err());
        let session = storage
            .login("ADMIN", "correct horse battery", "127.0.0.1")
            .await
            .unwrap();
        assert_eq!(session.user.id, id);
        assert!(storage.login("admin", "nope", "127.0.0.1").await.is_err());

        let loaded = storage
            .session_for_token(&session.token)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.csrf_token, session.csrf_token);
        let actor = storage.actor_for_session(&loaded).await.unwrap();
        assert!(actor.is_admin);
        assert!(actor.can(cadence_core::Permission::ManageService));

        // last administrator protection
        assert!(storage.delete_user(id).await.is_err());
        assert!(storage
            .update_user(id, None, Some(false), None)
            .await
            .is_err());

        // password change invalidates sessions
        storage
            .update_user(id, None, None, Some("new password 42"))
            .await
            .unwrap();
        assert!(storage
            .session_for_token(&session.token)
            .await
            .unwrap()
            .is_none());

        // custom role lifecycle
        let role = Role {
            id: "vip".into(),
            name: "VIP".into(),
            description: String::new(),
            permissions: PermissionSet::from_names(&["skip_track"]),
            ts_server_groups: vec![5],
            ts_unique_ids: vec![],
            built_in: false,
            default_for_unknown: false,
        };
        storage.save_role(&role).await.unwrap();
        assert_eq!(
            storage.get_role("vip").await.unwrap().ts_server_groups,
            vec![5]
        );
        let vip = storage
            .create_user("vip", "password-123", "vip")
            .await
            .unwrap();
        assert!(storage.delete_role("vip").await.is_err());
        storage.delete_user(vip).await.unwrap();
        storage.delete_role("vip").await.unwrap();
        assert!(storage.get_role("vip").await.is_err());
        assert!(storage.delete_role(ROLE_ADMIN).await.is_err());
    }
}
