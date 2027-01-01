use sqlx::PgPool;

const INITIAL_SEEDS: &str = r#"
INSERT INTO roles (name, description) VALUES
    ('superuser', 'Platform-level unrestricted operator'),
    ('admin', 'Cafe administrator'),
    ('owner', 'Cafe owner'),
    ('manager', 'Restaurant manager'),
    ('waiter', 'Floor and order service'),
    ('cashier', 'Checkout and payment operations'),
    ('chef', 'Kitchen operations'),
    ('staff', 'General staff access')
ON CONFLICT (name) DO NOTHING;

INSERT INTO permissions (name, description) VALUES
    ('system:admin', 'Manage cafe-wide configuration'),
    ('users:manage', 'Create and manage cafe login accounts'),
    ('staff:manage', 'Manage staff and attendance'),
    ('activity:read', 'Inspect team activity timeline, login events, and permission diffs'),
    ('activity:delete', 'Delete or purge team activity audit logs'),
    ('menu:read', 'Read menu catalog'),
    ('menu:write', 'Manage menu catalog'),
    ('sold_out:write', 'Manage Sold Out Today availability overrides'),
    ('tables:read', 'Read floor and table state'),
    ('tables:write', 'Manage tables and reservations'),
    ('reservations:write', 'Create, update, seat, and cancel customer table reservations'),
    ('orders:read', 'Read orders'),
    ('orders:write', 'Create and update orders'),
    ('kitchen:read', 'Read kitchen tickets'),
    ('kitchen:write', 'Update kitchen ticket state'),
    ('customers:read', 'Read customer records'),
    ('customers:write', 'Manage customer records'),
    ('waitlist:write', 'Manage walk-in waitlist'),
    ('checkout:calculate', 'Calculate checkout totals'),
    ('invoices:read', 'Read invoices'),
    ('invoices:write', 'Create and settle invoices'),
    ('inventory:read', 'Read inventory and stock ledgers'),
    ('inventory:write', 'Manage inventory and purchases'),
    ('reports:read', 'Read reports and drill-downs'),
    ('expenditure:write', 'Record, edit, and delete operational expenditures'),
    ('settings:read', 'Read user and cafe settings'),
    ('settings:write', 'Update user and cafe settings'),
    ('integrations:read', 'Read integration service status'),
    ('notifications:read', 'Read and update the user''s notification inbox'),
    ('ai:use', 'Use the AI assistant to inspect cafe operations'),
    ('sync:read', 'Read cafe synchronization data'),
    ('sync:write', 'Submit cafe synchronization changes'),
    ('api_keys:manage', 'Create, rotate, and revoke API keys')
ON CONFLICT (name) DO NOTHING;

INSERT INTO role_permissions (role_id, permission_id)
SELECT r.id, p.id
FROM roles r CROSS JOIN permissions p
WHERE r.name IN ('superuser', 'owner')
  AND NOT EXISTS (
      SELECT 1 FROM role_permissions existing WHERE existing.role_id = r.id
  )
ON CONFLICT (role_id, permission_id) DO NOTHING;

INSERT INTO role_permissions (role_id, permission_id)
SELECT r.id, p.id
FROM roles r CROSS JOIN permissions p
WHERE r.name = 'admin'
  AND p.name <> 'activity:delete'
  AND NOT EXISTS (
      SELECT 1 FROM role_permissions existing WHERE existing.role_id = r.id
  )
ON CONFLICT (role_id, permission_id) DO NOTHING;

INSERT INTO role_permissions (role_id, permission_id)
SELECT r.id, p.id
FROM roles r CROSS JOIN permissions p
WHERE r.name = 'manager'
  AND p.name NOT IN ('api_keys:manage', 'activity:delete')
  AND NOT EXISTS (
      SELECT 1 FROM role_permissions existing WHERE existing.role_id = r.id
  )
ON CONFLICT (role_id, permission_id) DO NOTHING;

INSERT INTO role_permissions (role_id, permission_id)
SELECT r.id, p.id
FROM (VALUES
    ('waiter', 'menu:read'),
    ('waiter', 'tables:read'),
    ('waiter', 'tables:write'),
    ('waiter', 'reservations:write'),
    ('waiter', 'orders:read'),
    ('waiter', 'orders:write'),
    ('waiter', 'customers:read'),
    ('waiter', 'customers:write'),
    ('waiter', 'waitlist:write'),
    ('waiter', 'notifications:read'),
    ('cashier', 'menu:read'),
    ('cashier', 'tables:read'),
    ('cashier', 'orders:read'),
    ('cashier', 'orders:write'),
    ('cashier', 'customers:read'),
    ('cashier', 'customers:write'),
    ('cashier', 'checkout:calculate'),
    ('cashier', 'invoices:read'),
    ('cashier', 'invoices:write'),
    ('cashier', 'notifications:read'),
    ('chef', 'menu:read'),
    ('chef', 'sold_out:write'),
    ('chef', 'orders:read'),
    ('chef', 'kitchen:read'),
    ('chef', 'kitchen:write'),
    ('chef', 'notifications:read')
) AS assignment(role_name, permission_name)
JOIN roles r ON r.name = assignment.role_name
JOIN permissions p ON p.name = assignment.permission_name
WHERE NOT EXISTS (
    SELECT 1 FROM role_permissions existing WHERE existing.role_id = r.id
)
ON CONFLICT (role_id, permission_id) DO NOTHING;
"#;

pub async fn seed_initial_data(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::raw_sql(INITIAL_SEEDS)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(())
}
