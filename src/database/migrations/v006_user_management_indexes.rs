use super::Migration;

const SQL: &str = r#"
CREATE INDEX idx_user_logins_cafe_created
    ON user_logins(cafe_id, created_at DESC, id DESC);
CREATE INDEX idx_user_logins_cafe_first_name_prefix
    ON user_logins(cafe_id, lower(first_name) text_pattern_ops);
CREATE INDEX idx_user_logins_cafe_last_name_prefix
    ON user_logins(cafe_id, lower(last_name) text_pattern_ops);
CREATE INDEX idx_user_logins_cafe_username_prefix
    ON user_logins(cafe_id, lower(username) text_pattern_ops);
CREATE INDEX idx_user_logins_cafe_email_prefix
    ON user_logins(cafe_id, lower(email) text_pattern_ops);
CREATE INDEX idx_user_logins_cafe_phone_prefix
    ON user_logins(cafe_id, phone_number text_pattern_ops);
CREATE INDEX idx_user_logins_cafe_iso_code_prefix
    ON user_logins(cafe_id, lower(iso_code) text_pattern_ops);
CREATE INDEX idx_auth_sessions_user_created
    ON auth_sessions(user_id, created_at DESC);
"#;

pub(crate) const MIGRATION: Migration = Migration {
    version: 6,
    name: "user_management_indexes",
    sql: SQL,
};
