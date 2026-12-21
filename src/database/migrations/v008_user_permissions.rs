use super::Migration;

const SQL: &str = r#"
CREATE TABLE user_permissions (
    user_id BIGINT NOT NULL REFERENCES user_logins(id) ON DELETE CASCADE,
    permission_id BIGINT NOT NULL REFERENCES permissions(id) ON DELETE CASCADE,
    granted_by_user_id BIGINT REFERENCES user_logins(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_id, permission_id)
);

CREATE INDEX idx_user_permissions_permission_user
    ON user_permissions(permission_id, user_id);
"#;

pub(crate) const MIGRATION: Migration = Migration {
    version: 8,
    name: "user_permissions",
    sql: SQL,
};
