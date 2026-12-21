use super::Migration;

const SQL: &str = r#"
DELETE FROM role_permissions
WHERE role_id = (SELECT id FROM roles WHERE name = 'staff')
  AND permission_id = (SELECT id FROM permissions WHERE name = 'staff:manage');
"#;

pub(crate) const MIGRATION: Migration = Migration {
    version: 4,
    name: "rbac_least_privilege",
    sql: SQL,
};
