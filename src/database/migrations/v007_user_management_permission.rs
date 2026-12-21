use super::Migration;

const SQL: &str = r#"
INSERT INTO permissions (name, description)
VALUES ('users:manage', 'Create and manage cafe login accounts')
ON CONFLICT (name) DO NOTHING;

INSERT INTO role_permissions (role_id, permission_id)
SELECT r.id, p.id
FROM roles r
CROSS JOIN permissions p
WHERE r.name IN ('superuser', 'admin', 'owner', 'manager')
  AND p.name = 'users:manage'
ON CONFLICT (role_id, permission_id) DO NOTHING;
"#;

pub(crate) const MIGRATION: Migration = Migration {
    version: 7,
    name: "user_management_permission",
    sql: SQL,
};
