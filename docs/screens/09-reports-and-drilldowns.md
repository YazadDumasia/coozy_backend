# 09 — BI Reports & Drill-Downs

**Flutter Package:** `reports` (`ReportsMainPage`, `ReportDetailPage`) + KPI consumer `home_page` (`HomeScreen`)  
**Backend Modules:** [`src/http/reports.rs`](../../src/http/reports.rs), [`src/http/reports/analytics.rs`](../../src/http/reports/analytics.rs), [`src/http/reports/forecasting.rs`](../../src/http/reports/forecasting.rs), [`src/http/reports/drill_down.rs`](../../src/http/reports/drill_down.rs)

---

## Screen & Route Mapping

| Flutter View | Route / Slug | Endpoint | Permission |
|---|---|---|---|
| `ReportsMainPage` | Summary cards | `GET /api/v1/reports/{report_name}` (all 22 report slugs) | `reports:read` |
| `ReportDetailPage` | `/reports/detail/:type` | `GET /api/v1/reports/{report_name}` + `GET /api/v1/reports/drill-down/{drill_down_name}` | `reports:read` |

---

## 1. Reports Endpoint: `GET /api/v1/reports/{report_name}`

### Shared Query Parameters (`ReportQuery`)
| Parameter | Type | Notes |
|---|---|---|
| `from`, `to` | String (`RFC3339` or `DD-MM-YYYY`) | Defaults to last 30 days; bounded by `max_report_days` server config (`from <= to`). |
| `format` | String | `daily` (default, `DD-MM-YYYY`), `weekly` (`IYYY-"W"IW`), `monthly` (`YYYY-MM`), `yearly` (`YYYY`). |
| `limit` | `i64` | Top-N row cap (e.g. `1..100`, default `15` for `top-selling-items`). |
| `forecast_days` | `usize` | Used by `demand-insights`. |
| `item_name` | String | Optional menu item filter (`menu-item-sales`, etc.). |
| `status` | String | Optional filter (e.g., `inventory-stock`). |
| `today_start`, `today_end`, `yesterday_start`, `yesterday_end` | String (`RFC3339` or `DD-MM-YYYY`) | Optional explicit local-day boundaries for `business-overview`. |

### Complete Catalogue of All 22 `{report_name}` Slugs

#### Object Responses (5 Reports)
1. **`business-overview`**: `{ today_revenue, yesterday_revenue, revenue_change_pct, today_orders, today_aov, today_other_income, today_expenses, today_net_profit, today_net_margin_pct, low_stock_count, out_of_stock_count }`
2. **`sales-dashboard`**: `{ total_revenue, net_profit, total_cost, total_invoices, average_order_value, total_tax, total_discount }`
3. **`profit-loss`**: `{ total_invoices, gross_sales, total_discount, total_tax, net_revenue, total_cogs, gross_profit, gross_margin_pct, other_income, total_purchases, total_expenditure, net_profit, net_margin_pct }`
4. **`top-selling-items`**: `{ top_by_quantity: [{ item_name, total_quantity, total_revenue, total_cost }], top_by_revenue: [...], total_menu_quantity, total_menu_revenue }`
5. **`demand-insights`**: `DemandInsightsResponse`:
   `{ expected_tomorrow_sales, predicted_tomorrow_orders, seven_day_projected_revenue, seven_day_projected_orders, growth_trend_percentage, has_sales_history, has_hourly_data, has_consumption_history, sales_forecast, weekday_patterns, hourly_demand, dish_forecasts, upcoming_reservations, depletion_forecasts, reorder_recommendations, combo_opportunities, bcg_highlights, brief_signals }`

#### Array Responses (17 Reports — `data` is a JSON array)
6. **`sales-trends`**: `[{ period, invoice_count, gross_sales, total_tax, total_discount, net_total, total_cost, profit, profit_margin_pct }]`
7. **`daily-sales`**: `[{ sale_date, total_invoices, daily_sales, daily_cost, daily_profit, profit_margin_pct }]`
8. **`monthly-sales`**: `[{ sale_month, total_invoices, monthly_sales, monthly_cost, monthly_profit, profit_margin_pct }]`
9. **`menu-item-sales`**: `[{ item_name, period, quantity_sold, total_amount, total_cost, total_profit, profit_percentage }]`
10. **`payment-modes`**: `[{ payment_method, transaction_count, total_amount, percentage }]`
11. **`menu-engineering`**: `[{ item_name, quantity_sold, revenue, cost, profit, profit_margin_pct, quadrant }]`
12. **`peak-hours`**: `[{ hour, order_count, total_revenue, average_order_value }]`
13. **`category-sales`**: `[{ category_name, quantity_sold, total_amount, total_cost, profit }]`
14. **`order-types`**: `[{ order_type, completed_orders, canceled_orders, total_revenue, canceled_amount, average_order_value }]`
15. **`customer-insights`**: `[{ customer_id, customer_name, phone_number, order_count, total_spent, avg_order_value, loyalty_tier, points_balance }]`
16. **`table-performance`**: `[{ table_name, seat_count, order_count, total_revenue, avg_order_value }]`
17. **`discount-tax`**: `[{ period, invoice_count, gross_sales, total_discount, taxable_amount, total_tax, net_total, discount_rate_pct }]`
18. **`staff-attendance`**: `[{ employee_id, employee_name, position, monthly_salary, present_days, half_days, absent_days, total_records, attendance_rate_pct }]`
19. **`inventory-stock`**: `[{ inventory_id, item_name, purchase_unit, current_stock, min_threshold, reorder_quantity, alert_severity }]`
20. **`purchases`**: `[{ item_name, purchase_unit, total_qty, total_cost, period }]`
21. **`expenditures`**: `[{ category_name, type, total_amount, entry_count, period }]`
22. **`stock-adjustments`**: `[{ id, inventory_id, inventory_name, is_addition, adjusted_qty, previous_stock, new_stock, reason, created_date }]`

---

## 2. Drill-Down Endpoint: `GET /api/v1/reports/drill-down/{drill_down_name}`

### Query Parameters (`DrillDownQuery`)
`from`, `to`, `kind` (`period` | `paymentmode` | `peakhour`), `period`, `format`, `payment_method`, `hour`, `category_name`, `item_name`, `order_type` (`dine_in` / `takeaway` / `delivery`), `customer_id`, `table_name`, `employee_id`, `inventory_id`, `type`.

### All 9 `{drill_down_name}` Slugs & Returned Keys
| Slug | Required / Primary Filter(s) | Response `data` Keys |
|---|---|---|
| `period-sales` | `from`, `to`, optional `kind` + (`period` \| `payment_method` \| `hour`), `format` | `total_invoices`, `gross_sales`, `total_discount`, `taxable_amount`, `total_tax`, `net_total`, `total_cost`, `invoices`, `top_items`, `payment_splits` |
| `category-items` | `category_name`, `from`, `to` | `category_name`, `total_quantity`, `total_revenue`, `total_cost`, `items` |
| `menu-item` | `item_name`, `from`, `to` | `item_name`, `category_name`, `total_quantity`, `total_revenue`, `total_cost`, `invoice_count`, `recent_lines` |
| `order-channel` | `order_type`, `from`, `to` | `order_type`, `completed_orders`, `canceled_orders`, `total_revenue`, `canceled_amount`, `orders`, `top_items` |
| `customer` | `customer_id`, `from`, `to` | `customer_id`, `customer_name`, `phone_number`, `loyalty_tier`, `points_balance`, `lifetime_earned`, `lifetime_redeemed`, `all_time_spent`, `all_time_visits`, `period_orders`, `period_spent`, `invoices`, `favorite_items`, `loyalty_history` |
| `table` | `table_name`, `from`, `to` | `table_name`, `seat_count`, `order_count`, `total_revenue`, `orders`, `top_items` |
| `staff-shift` | `employee_id`, `from`, `to` | `employee_id`, `employee_name`, `position`, `monthly_salary`, `joining_date`, `working_hours`, `present_days`, `half_days`, `absent_days`, `total_records`, `attendance_logs`, `leaves` |
| `inventory-ledger` | `inventory_id`, `from`, `to` | `inventory_id`, `item_name`, `purchase_unit`, `current_stock`, `min_threshold`, `reorder_quantity`, `preferred_supplier`, `active_alerts_count`, `purchases`, `adjustments` |
| `expenditure` | `category_name`, optional `type`, `from`, `to` | `category_name`, `type_filter`, `period_label`, `vouchers` |
