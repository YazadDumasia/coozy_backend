use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Duration, NaiveDate};
use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SalesForecastPoint {
    pub date: String,
    pub projected_revenue: f64,
    pub predicted_orders: i64,
    pub lower_bound: f64,
    pub upper_bound: f64,
    pub day_of_week: u32,
    pub seasonal_factor: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct WeekdayPatternPoint {
    pub weekday: u32,
    pub average_sales: f64,
    pub average_orders: f64,
    pub relative_index: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HourlyDemandPoint {
    pub hour_of_day: i32,
    pub order_count: i64,
    pub total_sales: f64,
    pub is_peak_hour: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StockDepletionForecast {
    pub inventory_id: i64,
    pub inventory_name: String,
    pub current_stock: f64,
    pub unit: String,
    pub daily_consumption_rate: f64,
    pub estimated_days_remaining: f64,
    pub is_urgent_reorder: bool,
    pub min_threshold: f64,
    pub reorder_quantity: f64,
    pub preferred_supplier: String,
    pub estimated_unit_cost: f64,
    pub waste_consumed_qty: f64,
    pub has_consumption: bool,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum ReorderUrgency {
    Critical,
    Soon,
    Watch,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ReorderRecommendation {
    pub inventory_id: i64,
    pub inventory_name: String,
    pub current_stock: f64,
    pub min_threshold: f64,
    pub reorder_quantity: f64,
    pub unit: String,
    pub daily_consumption_rate: f64,
    pub estimated_days_remaining: f64,
    pub suggested_reorder_qty: f64,
    pub preferred_supplier: String,
    pub estimated_unit_cost: f64,
    pub estimated_total_cost: f64,
    pub urgency: ReorderUrgency,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MenuEngineeringCategory {
    Star,
    Plowhorse,
    Puzzle,
    Dog,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MenuEngineeringItem {
    pub item_id: i64,
    pub name: String,
    pub total_quantity_sold: i64,
    pub total_revenue: f64,
    pub unit_margin: f64,
    pub margin_percentage: f64,
    pub category: MenuEngineeringCategory,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DishDemandForecast {
    pub item_id: i64,
    pub item_name: String,
    pub tomorrow_predicted_units: i64,
    pub seven_day_predicted_units: i64,
    pub recent_daily_average: f64,
    pub trend_delta_pct: f64,
    pub unit_margin: f64,
    pub margin_percentage: f64,
    pub category: MenuEngineeringCategory,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ReservationPrepWindow {
    pub date_iso: String,
    pub reservation_count: i64,
    pub total_guests: i64,
    pub morning_guests: i64,
    pub afternoon_guests: i64,
    pub evening_guests: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ComboOpportunity {
    pub item_a_id: i64,
    pub item_a_name: String,
    pub item_b_id: i64,
    pub item_b_name: String,
    pub co_order_count: i64,
    pub support_pct: f64,
    pub combined_unit_price: f64,
    pub already_in_combo: bool,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum InsightsBriefSignalType {
    RevenueMomentum,
    PeakRushWindow,
    UrgentReorderAction,
    ReservationLoad,
    ComboOpportunity,
    WasteWatch,
    TopStarItem,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum InsightsBriefSeverity {
    Info,
    Positive,
    Warning,
    Critical,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct InsightsBriefSignal {
    #[serde(rename = "type")]
    pub signal_type: InsightsBriefSignalType,
    pub severity: InsightsBriefSeverity,
    pub primary_text: String,
    pub secondary_text: String,
    pub numeric_value: f64,
    pub count_value: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DemandInsightsResponse {
    pub expected_tomorrow_sales: f64,
    pub predicted_tomorrow_orders: i64,
    pub seven_day_projected_revenue: f64,
    pub seven_day_projected_orders: i64,
    pub growth_trend_percentage: f64,
    pub has_sales_history: bool,
    pub has_hourly_data: bool,
    pub has_consumption_history: bool,
    pub sales_forecast: Vec<SalesForecastPoint>,
    pub weekday_patterns: Vec<WeekdayPatternPoint>,
    pub hourly_demand: Vec<HourlyDemandPoint>,
    pub dish_forecasts: Vec<DishDemandForecast>,
    pub upcoming_reservations: Vec<ReservationPrepWindow>,
    pub depletion_forecasts: Vec<StockDepletionForecast>,
    pub reorder_recommendations: Vec<ReorderRecommendation>,
    pub combo_opportunities: Vec<ComboOpportunity>,
    pub bcg_highlights: Vec<MenuEngineeringItem>,
    pub brief_signals: Vec<InsightsBriefSignal>,
}

#[derive(Debug, Clone)]
pub struct DailySalesRow {
    pub date: NaiveDate,
    pub sales: f64,
    pub orders: f64,
}

#[derive(Debug, Clone)]
pub struct HourlyRawRow {
    pub hour: i32,
    pub orders: i64,
    pub sales: f64,
}

#[derive(Debug, Clone)]
pub struct InventoryItemRow {
    pub id: i64,
    pub name: String,
    pub current_stock: f64,
    pub purchase_unit: String,
    pub min_threshold: f64,
    pub reorder_quantity: f64,
    pub preferred_supplier: String,
    pub preferred_unit_cost: f64,
    pub last_purchase_unit_cost: f64,
}

#[derive(Debug, Clone)]
pub struct ConsumptionRow {
    pub inventory_id: i64,
    pub consumed_qty: f64,
    pub waste_qty: f64,
}

#[derive(Debug, Clone)]
pub struct MenuEngineeringRawRow {
    pub item_id: i64,
    pub item_name: String,
    pub total_quantity: i64,
    pub total_revenue: f64,
    pub total_cost: f64,
}

#[derive(Debug, Clone)]
pub struct MenuItemDailyRow {
    pub item_id: i64,
    pub item_name: String,
    pub sale_date: NaiveDate,
    pub total_quantity: i64,
}

#[derive(Debug, Clone)]
pub struct ReservationRawRow {
    pub date_iso: String,
    pub hour_of_day: i32,
    pub reservation_count: i64,
    pub total_guests: i64,
}

#[derive(Debug, Clone)]
pub struct CoOrderedPairRawRow {
    pub item_a_id: i64,
    pub item_a_name: String,
    pub item_b_id: i64,
    pub item_b_name: String,
    pub pair_orders: i64,
    pub item_a_orders: i64,
    pub item_b_orders: i64,
    pub item_a_avg_price: f64,
    pub item_b_avg_price: f64,
    pub already_in_combo: bool,
}

pub struct SalesForecastOutput {
    pub forecasts: Vec<SalesForecastPoint>,
    pub weekday_patterns: Vec<WeekdayPatternPoint>,
    pub growth_trend_percentage: f64,
}

fn round_1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn round_2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn format_hour_label(hour_of_day: i32) -> String {
    let hour = if hour_of_day % 12 == 0 {
        12
    } else {
        hour_of_day % 12
    };
    let am_pm = if hour_of_day < 12 { "AM" } else { "PM" };
    format!("{hour} {am_pm}")
}

pub fn predict_sales_with_patterns(
    historical_sales: &[DailySalesRow],
    forecast_days: usize,
    analysis_end_date: Option<NaiveDate>,
    anchor_today: NaiveDate,
) -> SalesForecastOutput {
    if historical_sales.is_empty() || forecast_days == 0 {
        return SalesForecastOutput {
            forecasts: Vec::new(),
            weekday_patterns: Vec::new(),
            growth_trend_percentage: 0.0,
        };
    }

    let mut merged_by_date: BTreeMap<NaiveDate, (f64, f64)> = BTreeMap::new();
    for row in historical_sales {
        let entry = merged_by_date.entry(row.date).or_insert((0.0, 0.0));
        entry.0 += row.sales;
        entry.1 += row.orders;
    }

    let first_date = *merged_by_date.keys().next().unwrap();
    let last_hist_date = *merged_by_date.keys().next_back().unwrap();

    let mut gap_end = analysis_end_date.unwrap_or(last_hist_date);
    if gap_end > anchor_today && last_hist_date <= anchor_today {
        gap_end = anchor_today;
    }
    if gap_end < last_hist_date {
        gap_end = last_hist_date;
    }

    let raw_span_days = (gap_end - first_date).num_days() + 1;
    let span_days = raw_span_days.clamp(1, 3650);
    let effective_start = if raw_span_days > 3650 {
        gap_end - Duration::days(3649)
    } else {
        first_date
    };

    let mut daily_points = Vec::with_capacity(span_days as usize);
    for offset in 0..span_days {
        let d = effective_start + Duration::days(offset);
        let (sales, orders) = merged_by_date.get(&d).copied().unwrap_or((0.0, 0.0));
        daily_points.push((d, sales, orders));
    }

    let mut weekday_sales_sum = [0.0_f64; 8];
    let mut weekday_orders_sum = [0.0_f64; 8];
    let mut weekday_counts = [0_usize; 8];
    let mut total_sales = 0.0_f64;

    for (d, sales, orders) in &daily_points {
        let wd = d.weekday().number_from_monday() as usize;
        weekday_sales_sum[wd] += *sales;
        weekday_orders_sum[wd] += *orders;
        weekday_counts[wd] += 1;
        total_sales += *sales;
    }

    let overall_mean_sales = total_sales / daily_points.len() as f64;
    let use_seasonality = daily_points.len() >= 14 && overall_mean_sales > 0.0;
    let mut seasonal_factors = [1.0_f64; 8];
    let mut weekday_patterns = Vec::with_capacity(7);

    for wd in 1..=7 {
        let cnt = weekday_counts[wd];
        let avg_sales = if cnt > 0 {
            weekday_sales_sum[wd] / cnt as f64
        } else {
            0.0
        };
        let avg_orders = if cnt > 0 {
            weekday_orders_sum[wd] / cnt as f64
        } else {
            0.0
        };
        let raw_rel = if overall_mean_sales > 0.0 && cnt > 0 {
            avg_sales / overall_mean_sales
        } else {
            1.0
        };
        let damped = if use_seasonality && cnt >= 2 {
            (0.65 * raw_rel + 0.35).clamp(0.55, 1.75)
        } else {
            1.0
        };
        seasonal_factors[wd] = damped;
        weekday_patterns.push(WeekdayPatternPoint {
            weekday: wd as u32,
            average_sales: round_2(avg_sales),
            average_orders: round_1(avg_orders),
            relative_index: round_2(if cnt > 0 && overall_mean_sales > 0.0 {
                raw_rel
            } else {
                1.0
            }),
        });
    }

    let alpha = 0.35_f64;
    let beta = 0.2_f64;

    let deseason_sales: Vec<f64> = daily_points
        .iter()
        .map(|(d, sales, _)| *sales / seasonal_factors[d.weekday().number_from_monday() as usize])
        .collect();
    let deseason_orders: Vec<f64> = daily_points
        .iter()
        .map(|(d, _, orders)| *orders / seasonal_factors[d.weekday().number_from_monday() as usize])
        .collect();

    let mut level = deseason_sales[0];
    let mut trend = if deseason_sales.len() > 1 {
        deseason_sales[1] - deseason_sales[0]
    } else {
        0.0
    };
    let mut order_level = deseason_orders[0];
    let mut order_trend = if deseason_orders.len() > 1 {
        deseason_orders[1] - deseason_orders[0]
    } else {
        0.0
    };
    let mut variance_sum = 0.0_f64;

    for t in 1..deseason_sales.len() {
        let val = deseason_sales[t];
        let prev_level = level;
        level = alpha * val + (1.0 - alpha) * (prev_level + trend);
        trend = beta * (level - prev_level) + (1.0 - beta) * trend;

        let order_val = deseason_orders[t];
        let prev_order_level = order_level;
        order_level = alpha * order_val + (1.0 - alpha) * (prev_order_level + order_trend);
        order_trend = beta * (order_level - prev_order_level) + (1.0 - beta) * order_trend;

        let diff = val - (prev_level + trend);
        variance_sum += diff * diff;
    }

    if level > 0.0 {
        trend = trend.clamp(-level * 0.25, level * 0.25);
    }
    if order_level > 0.0 {
        order_trend = order_trend.clamp(-order_level * 0.25, order_level * 0.25);
    }

    let std_dev = if deseason_sales.len() > 1 {
        (variance_sum / (deseason_sales.len() - 1) as f64).sqrt()
    } else {
        0.0
    };

    let forecast_anchor = if last_hist_date > anchor_today {
        last_hist_date
    } else {
        anchor_today
    };

    let mut forecasts = Vec::with_capacity(forecast_days);
    for m in 1..=forecast_days {
        let future_date = forecast_anchor + Duration::days(m as i64);
        let wd = future_date.weekday().number_from_monday();
        let factor = seasonal_factors[wd as usize];

        let projected_sales = ((level + m as f64 * trend) * factor).max(0.0);
        let projected_orders = ((order_level + m as f64 * order_trend) * factor)
            .round()
            .max(0.0) as i64;
        let error_margin = 1.28 * std_dev * (m as f64).sqrt() * factor;
        let lower = (projected_sales - error_margin).max(0.0);
        let upper = projected_sales + error_margin;

        forecasts.push(SalesForecastPoint {
            date: future_date.format("%Y-%m-%d").to_string(),
            projected_revenue: round_2(projected_sales),
            predicted_orders: projected_orders,
            lower_bound: round_2(lower),
            upper_bound: round_2(upper),
            day_of_week: wd,
            seasonal_factor: round_2(factor),
        });
    }

    let mut growth_trend = 0.0_f64;
    if daily_points.len() >= 2 {
        let half = daily_points.len() / 2;
        let first_avg = daily_points[..half].iter().map(|p| p.1).sum::<f64>() / half as f64;
        let second_avg = daily_points[half..].iter().map(|p| p.1).sum::<f64>()
            / (daily_points.len() - half) as f64;
        if first_avg > 0.0 {
            growth_trend = ((second_avg - first_avg) / first_avg) * 100.0;
        } else if second_avg > 0.0 {
            growth_trend = 100.0;
        }
    }

    SalesForecastOutput {
        forecasts,
        weekday_patterns,
        growth_trend_percentage: round_1(growth_trend),
    }
}

pub fn analyze_hourly_demand(hourly_raw: &[HourlyRawRow]) -> Vec<HourlyDemandPoint> {
    let mut map = [(0_i64, 0.0_f64); 24];
    let mut max_orders = 0_i64;
    let mut total_orders = 0_i64;

    for row in hourly_raw {
        if (0..24).contains(&row.hour) {
            let idx = row.hour as usize;
            map[idx] = (row.orders, row.sales);
            total_orders += row.orders;
            if row.orders > max_orders {
                max_orders = row.orders;
            }
        }
    }

    if total_orders <= 0 {
        return Vec::new();
    }

    let threshold = if max_orders > 0 {
        (max_orders as f64 * 0.75).round() as i64
    } else {
        1
    };

    (0..24)
        .map(|h| {
            let (orders, sales) = map[h];
            HourlyDemandPoint {
                hour_of_day: h as i32,
                order_count: orders,
                total_sales: round_2(sales),
                is_peak_hour: orders >= threshold && orders > 0,
            }
        })
        .collect()
}

pub fn forecast_depletion(
    current_inventory: &[InventoryItemRow],
    recent_consumption: &[ConsumptionRow],
    days_analyzed: i64,
) -> Vec<StockDepletionForecast> {
    let mut consumption_map: HashMap<i64, (f64, f64)> = HashMap::new();
    for row in recent_consumption {
        let entry = consumption_map
            .entry(row.inventory_id)
            .or_insert((0.0, 0.0));
        entry.0 += row.consumed_qty;
        entry.1 += row.waste_qty;
    }

    let denom = days_analyzed.max(1) as f64;
    let mut results: Vec<StockDepletionForecast> = current_inventory
        .iter()
        .map(|item| {
            let unit_cost = if item.preferred_unit_cost > 0.0 {
                item.preferred_unit_cost
            } else {
                item.last_purchase_unit_cost
            };
            let (total_consumed, waste_consumed) =
                consumption_map.get(&item.id).copied().unwrap_or((0.0, 0.0));
            let daily_rate = total_consumed / denom;
            let has_consumption = daily_rate > 0.0;
            let days_remaining = if has_consumption {
                item.current_stock.max(0.0) / daily_rate
            } else if item.current_stock > 0.0 {
                999.0
            } else {
                0.0
            };
            let is_urgent = item.current_stock <= 0.0 || (has_consumption && days_remaining <= 2.5);

            StockDepletionForecast {
                inventory_id: item.id,
                inventory_name: item.name.clone(),
                current_stock: item.current_stock,
                unit: item.purchase_unit.clone(),
                daily_consumption_rate: round_2(daily_rate),
                estimated_days_remaining: round_1(days_remaining),
                is_urgent_reorder: is_urgent,
                min_threshold: item.min_threshold,
                reorder_quantity: item.reorder_quantity,
                preferred_supplier: item.preferred_supplier.trim().to_string(),
                estimated_unit_cost: round_2(unit_cost),
                waste_consumed_qty: round_2(waste_consumed),
                has_consumption,
            }
        })
        .collect();

    results.sort_by(|a, b| {
        b.is_urgent_reorder
            .cmp(&a.is_urgent_reorder)
            .then_with(|| b.has_consumption.cmp(&a.has_consumption))
            .then_with(|| {
                a.estimated_days_remaining
                    .total_cmp(&b.estimated_days_remaining)
            })
            .then_with(|| a.current_stock.total_cmp(&b.current_stock))
    });

    results
}

pub fn build_reorder_recommendations(
    forecasts: &[StockDepletionForecast],
    coverage_days: usize,
) -> Vec<ReorderRecommendation> {
    let mut recs = Vec::new();
    for f in forecasts {
        let below_min = f.current_stock <= f.min_threshold;
        let depleting_soon = f.has_consumption && f.estimated_days_remaining <= 14.0;
        if !below_min && !depleting_soon {
            continue;
        }

        let urgency =
            if f.current_stock <= 0.0 || (f.has_consumption && f.estimated_days_remaining <= 2.5) {
                ReorderUrgency::Critical
            } else if below_min || (f.has_consumption && f.estimated_days_remaining <= 7.0) {
                ReorderUrgency::Soon
            } else {
                ReorderUrgency::Watch
            };

        let needed_for_horizon =
            ((f.daily_consumption_rate * coverage_days as f64) - f.current_stock).max(0.0);
        let deficit_below_min = (f.min_threshold - f.current_stock).max(0.0);
        let raw_needed = needed_for_horizon.max(deficit_below_min);
        let suggested_qty = if below_min || urgency != ReorderUrgency::Watch {
            f.reorder_quantity.max(raw_needed.ceil())
        } else if raw_needed > 0.0 {
            raw_needed.ceil()
        } else if f.reorder_quantity > 0.0 {
            f.reorder_quantity
        } else {
            1.0
        };
        let total_cost = suggested_qty * f.estimated_unit_cost;

        recs.push(ReorderRecommendation {
            inventory_id: f.inventory_id,
            inventory_name: f.inventory_name.clone(),
            current_stock: f.current_stock,
            min_threshold: f.min_threshold,
            reorder_quantity: f.reorder_quantity,
            unit: f.unit.clone(),
            daily_consumption_rate: f.daily_consumption_rate,
            estimated_days_remaining: f.estimated_days_remaining,
            suggested_reorder_qty: round_1(suggested_qty),
            preferred_supplier: f.preferred_supplier.clone(),
            estimated_unit_cost: f.estimated_unit_cost,
            estimated_total_cost: round_2(total_cost),
            urgency,
        });
    }

    recs.sort_by(|a, b| {
        a.urgency.cmp(&b.urgency).then_with(|| {
            a.estimated_days_remaining
                .total_cmp(&b.estimated_days_remaining)
        })
    });
    recs
}

pub fn compute_menu_engineering(raw: &[MenuEngineeringRawRow]) -> Vec<MenuEngineeringItem> {
    if raw.is_empty() {
        return Vec::new();
    }

    let mut total_volume = 0.0_f64;
    let mut total_margin_sum = 0.0_f64;
    let mut parsed = Vec::with_capacity(raw.len());

    for row in raw {
        let qty = row.total_quantity;
        let revenue = row.total_revenue;
        let unit_price = if qty > 0 { revenue / qty as f64 } else { 0.0 };
        let unit_cost = if qty > 0 {
            row.total_cost / qty as f64
        } else {
            0.0
        };
        let unit_margin = unit_price - unit_cost;
        let margin_pct = if unit_price > 0.0 {
            (unit_margin / unit_price) * 100.0
        } else {
            0.0
        };

        total_volume += qty as f64;
        total_margin_sum += unit_margin;
        parsed.push((row, unit_margin, margin_pct));
    }

    let avg_volume = total_volume / raw.len() as f64;
    let avg_margin = total_margin_sum / raw.len() as f64;

    parsed
        .into_iter()
        .map(|(row, unit_margin, margin_pct)| {
            let is_high_sales = row.total_quantity as f64 >= avg_volume;
            let is_high_margin = unit_margin >= avg_margin;
            let category = match (is_high_sales, is_high_margin) {
                (true, true) => MenuEngineeringCategory::Star,
                (true, false) => MenuEngineeringCategory::Plowhorse,
                (false, true) => MenuEngineeringCategory::Puzzle,
                (false, false) => MenuEngineeringCategory::Dog,
            };

            MenuEngineeringItem {
                item_id: row.item_id,
                name: row.item_name.clone(),
                total_quantity_sold: row.total_quantity,
                total_revenue: round_2(row.total_revenue),
                unit_margin: round_2(unit_margin),
                margin_percentage: round_1(margin_pct),
                category,
            }
        })
        .collect()
}

pub fn predict_dish_demand(
    menu_item_daily_history: &[MenuItemDailyRow],
    menu_matrix_items: &[MenuEngineeringItem],
    sales_forecasts: &[SalesForecastPoint],
    weekday_patterns: &[WeekdayPatternPoint],
    days_analyzed: i64,
    anchor_today: NaiveDate,
) -> Vec<DishDemandForecast> {
    if menu_item_daily_history.is_empty() && menu_matrix_items.is_empty() {
        return Vec::new();
    }

    let mut matrix_by_id: HashMap<i64, &MenuEngineeringItem> = HashMap::new();
    let mut matrix_by_name: HashMap<String, &MenuEngineeringItem> = HashMap::new();
    for m in menu_matrix_items {
        if m.item_id > 0 {
            matrix_by_id.insert(m.item_id, m);
        }
        matrix_by_name.insert(m.name.trim().to_lowercase(), m);
    }

    struct DishDailyAgg {
        id: i64,
        name: String,
        qty_by_day: HashMap<NaiveDate, i64>,
        total_qty: i64,
    }

    let mut item_daily: HashMap<String, DishDailyAgg> = HashMap::new();
    let mut earliest_sale_day: Option<NaiveDate> = None;
    let mut latest_sale_day: Option<NaiveDate> = None;

    for row in menu_item_daily_history {
        if row.total_quantity <= 0 {
            continue;
        }
        earliest_sale_day = Some(match earliest_sale_day {
            Some(prev) => prev.min(row.sale_date),
            None => row.sale_date,
        });
        latest_sale_day = Some(match latest_sale_day {
            Some(prev) => prev.max(row.sale_date),
            None => row.sale_date,
        });

        let name = row.item_name.trim().to_string();
        let key = format!("{}_{}", row.item_id, name.to_lowercase());
        let entry = item_daily.entry(key).or_insert_with(|| DishDailyAgg {
            id: row.item_id,
            name,
            qty_by_day: HashMap::new(),
            total_qty: 0,
        });
        *entry.qty_by_day.entry(row.sale_date).or_insert(0) += row.total_quantity;
        entry.total_qty += row.total_quantity;
    }

    let tomorrow = anchor_today + Duration::days(1);
    let weekday_factor_map: HashMap<u32, f64> = weekday_patterns
        .iter()
        .map(|w| (w.weekday, w.relative_index))
        .collect();
    let tomorrow_factor = sales_forecasts
        .first()
        .map(|p| p.seasonal_factor)
        .or_else(|| {
            weekday_factor_map
                .get(&tomorrow.weekday().number_from_monday())
                .copied()
        })
        .unwrap_or(1.0);
    let seven_day_factor_sum = if sales_forecasts.is_empty() {
        7.0
    } else {
        sales_forecasts.iter().map(|p| p.seasonal_factor).sum()
    };

    let span_days = match earliest_sale_day {
        Some(earliest) => {
            let days = if anchor_today > earliest {
                (anchor_today - earliest).num_days() + 1
            } else {
                1
            };
            days.min(days_analyzed.max(1)).max(1)
        }
        None => days_analyzed.max(1),
    };

    let recent_cutoff = latest_sale_day.unwrap_or(anchor_today) - Duration::days(6);
    let recent_window_days = span_days.clamp(1, 7);

    let mut results = Vec::new();
    if !item_daily.is_empty() {
        for entry in item_daily.into_values() {
            let matrix = if entry.id > 0 {
                matrix_by_id.get(&entry.id).copied()
            } else {
                None
            }
            .or_else(|| matrix_by_name.get(&entry.name.to_lowercase()).copied());

            let overall_avg = entry.total_qty as f64 / span_days as f64;
            let recent_sum: i64 = entry
                .qty_by_day
                .iter()
                .filter(|(day, _)| **day >= recent_cutoff)
                .map(|(_, qty)| *qty)
                .sum();
            let recent_avg = recent_sum as f64 / recent_window_days as f64;
            let blended_avg = if span_days >= 7 {
                0.6 * recent_avg + 0.4 * overall_avg
            } else {
                overall_avg
            };

            let tomorrow_units = (blended_avg * tomorrow_factor).round().max(0.0) as i64;
            let seven_day_units =
                ((blended_avg * seven_day_factor_sum).round().max(0.0) as i64).max(tomorrow_units);
            let delta_pct = if overall_avg > 0.0 {
                (((blended_avg * tomorrow_factor) - overall_avg) / overall_avg) * 100.0
            } else {
                0.0
            };

            results.push(DishDemandForecast {
                item_id: entry.id,
                item_name: entry.name,
                tomorrow_predicted_units: tomorrow_units,
                seven_day_predicted_units: seven_day_units,
                recent_daily_average: round_1(blended_avg),
                trend_delta_pct: round_1(delta_pct),
                unit_margin: matrix.map_or(0.0, |m| m.unit_margin),
                margin_percentage: matrix.map_or(0.0, |m| m.margin_percentage),
                category: matrix.map_or(MenuEngineeringCategory::Dog, |m| m.category),
            });
        }
    } else {
        for m in menu_matrix_items {
            let avg = m.total_quantity_sold as f64 / days_analyzed.max(1) as f64;
            let tomorrow_units = (avg * tomorrow_factor).round().max(0.0) as i64;
            let seven_day_units =
                ((avg * seven_day_factor_sum).round().max(0.0) as i64).max(tomorrow_units);
            results.push(DishDemandForecast {
                item_id: m.item_id,
                item_name: m.name.clone(),
                tomorrow_predicted_units: tomorrow_units,
                seven_day_predicted_units: seven_day_units,
                recent_daily_average: round_1(avg),
                trend_delta_pct: 0.0,
                unit_margin: m.unit_margin,
                margin_percentage: m.margin_percentage,
                category: m.category,
            });
        }
    }

    results.sort_by(|a, b| {
        b.seven_day_predicted_units
            .cmp(&a.seven_day_predicted_units)
            .then_with(|| b.tomorrow_predicted_units.cmp(&a.tomorrow_predicted_units))
    });
    results.truncate(15);
    results
}

pub fn build_reservation_prep_windows(rows: &[ReservationRawRow]) -> Vec<ReservationPrepWindow> {
    if rows.is_empty() {
        return Vec::new();
    }

    let mut grouped: BTreeMap<String, (i64, i64, i64, i64, i64)> = BTreeMap::new();
    for row in rows {
        let date_iso = row.date_iso.trim();
        if date_iso.is_empty() {
            continue;
        }
        let entry = grouped
            .entry(date_iso.to_string())
            .or_insert((0, 0, 0, 0, 0));
        entry.0 += row.reservation_count;
        entry.1 += row.total_guests;
        if row.hour_of_day < 12 {
            entry.2 += row.total_guests;
        } else if row.hour_of_day < 17 {
            entry.3 += row.total_guests;
        } else {
            entry.4 += row.total_guests;
        }
    }

    grouped
        .into_iter()
        .map(
            |(date_iso, (count, total, morning, afternoon, evening))| ReservationPrepWindow {
                date_iso,
                reservation_count: count,
                total_guests: total,
                morning_guests: morning,
                afternoon_guests: afternoon,
                evening_guests: evening,
            },
        )
        .collect()
}

pub fn build_combo_opportunities(rows: &[CoOrderedPairRawRow]) -> Vec<ComboOpportunity> {
    rows.iter()
        .filter(|row| row.pair_orders >= 2)
        .map(|row| {
            let union = row
                .pair_orders
                .max(row.item_a_orders + row.item_b_orders - row.pair_orders);
            let support_pct = if union > 0 {
                (row.pair_orders as f64 / union as f64) * 100.0
            } else {
                0.0
            };
            ComboOpportunity {
                item_a_id: row.item_a_id,
                item_a_name: row.item_a_name.clone(),
                item_b_id: row.item_b_id,
                item_b_name: row.item_b_name.clone(),
                co_order_count: row.pair_orders,
                support_pct: round_1(support_pct),
                combined_unit_price: round_2(row.item_a_avg_price + row.item_b_avg_price),
                already_in_combo: row.already_in_combo,
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn build_brief_signals(
    sales_forecasts: &[SalesForecastPoint],
    growth_trend_percentage: f64,
    hourly_demands: &[HourlyDemandPoint],
    depletion_forecasts: &[StockDepletionForecast],
    reorder_recommendations: &[ReorderRecommendation],
    upcoming_reservations: &[ReservationPrepWindow],
    combo_opportunities: &[ComboOpportunity],
    menu_matrix_items: &[MenuEngineeringItem],
) -> Vec<InsightsBriefSignal> {
    let mut signals = Vec::new();

    let urgent_reorders: Vec<&ReorderRecommendation> = reorder_recommendations
        .iter()
        .filter(|r| r.urgency == ReorderUrgency::Critical)
        .collect();
    if let Some(first_urgent) = urgent_reorders.first() {
        let total_cost: f64 = urgent_reorders.iter().map(|r| r.estimated_total_cost).sum();
        signals.push(InsightsBriefSignal {
            signal_type: InsightsBriefSignalType::UrgentReorderAction,
            severity: InsightsBriefSeverity::Critical,
            primary_text: first_urgent.inventory_name.clone(),
            secondary_text: String::new(),
            numeric_value: round_2(total_cost),
            count_value: urgent_reorders.len() as i64,
        });
    }

    if !sales_forecasts.is_empty() {
        let seven_day_total: f64 = sales_forecasts.iter().map(|p| p.projected_revenue).sum();
        signals.push(InsightsBriefSignal {
            signal_type: InsightsBriefSignalType::RevenueMomentum,
            severity: if growth_trend_percentage >= 0.0 {
                InsightsBriefSeverity::Positive
            } else {
                InsightsBriefSeverity::Warning
            },
            primary_text: String::new(),
            secondary_text: format!("{growth_trend_percentage:.1}"),
            numeric_value: round_2(seven_day_total),
            count_value: 0,
        });
    }

    let mut peak_hours: Vec<&HourlyDemandPoint> =
        hourly_demands.iter().filter(|h| h.is_peak_hour).collect();
    if !peak_hours.is_empty() {
        peak_hours.sort_by_key(|a| std::cmp::Reverse(a.order_count));
        let busiest = peak_hours[0];
        signals.push(InsightsBriefSignal {
            signal_type: InsightsBriefSignalType::PeakRushWindow,
            severity: InsightsBriefSeverity::Info,
            primary_text: format_hour_label(busiest.hour_of_day),
            secondary_text: String::new(),
            numeric_value: busiest.total_sales,
            count_value: peak_hours.len() as i64,
        });
    }

    if !upcoming_reservations.is_empty() {
        let total_guests: i64 = upcoming_reservations.iter().map(|r| r.total_guests).sum();
        let total_bookings: i64 = upcoming_reservations
            .iter()
            .map(|r| r.reservation_count)
            .sum();
        signals.push(InsightsBriefSignal {
            signal_type: InsightsBriefSignalType::ReservationLoad,
            severity: InsightsBriefSeverity::Info,
            primary_text: String::new(),
            secondary_text: total_bookings.to_string(),
            numeric_value: 0.0,
            count_value: total_guests,
        });
    }

    let mut waste_items: Vec<&StockDepletionForecast> = depletion_forecasts
        .iter()
        .filter(|d| d.waste_consumed_qty > 0.0)
        .collect();
    if !waste_items.is_empty() {
        waste_items.sort_by(|a, b| b.waste_consumed_qty.total_cmp(&a.waste_consumed_qty));
        let top_waste = waste_items[0];
        signals.push(InsightsBriefSignal {
            signal_type: InsightsBriefSignalType::WasteWatch,
            severity: InsightsBriefSeverity::Warning,
            primary_text: top_waste.inventory_name.clone(),
            secondary_text: top_waste.unit.clone(),
            numeric_value: top_waste.waste_consumed_qty,
            count_value: waste_items.len() as i64,
        });
    }

    if let Some(best) = combo_opportunities.iter().find(|c| !c.already_in_combo) {
        signals.push(InsightsBriefSignal {
            signal_type: InsightsBriefSignalType::ComboOpportunity,
            severity: InsightsBriefSeverity::Positive,
            primary_text: best.item_a_name.clone(),
            secondary_text: best.item_b_name.clone(),
            numeric_value: best.support_pct,
            count_value: best.co_order_count,
        });
    }

    let mut stars: Vec<&MenuEngineeringItem> = menu_matrix_items
        .iter()
        .filter(|m| m.category == MenuEngineeringCategory::Star)
        .collect();
    if !stars.is_empty() {
        stars.sort_by(|a, b| b.total_revenue.total_cmp(&a.total_revenue));
        let top_star = stars[0];
        signals.push(InsightsBriefSignal {
            signal_type: InsightsBriefSignalType::TopStarItem,
            severity: InsightsBriefSeverity::Positive,
            primary_text: top_star.name.clone(),
            secondary_text: String::new(),
            numeric_value: top_star.total_revenue,
            count_value: top_star.total_quantity_sold,
        });
    }

    signals
}

pub struct DemandInsightsInput {
    pub sales_history: Vec<DailySalesRow>,
    pub hourly_distribution: Vec<HourlyRawRow>,
    pub current_inventory: Vec<InventoryItemRow>,
    pub recent_consumption: Vec<ConsumptionRow>,
    pub menu_raw_data: Vec<MenuEngineeringRawRow>,
    pub menu_item_daily_history: Vec<MenuItemDailyRow>,
    pub co_ordered_pairs: Vec<CoOrderedPairRawRow>,
    pub upcoming_reservations: Vec<ReservationRawRow>,
    pub days_analyzed: i64,
    pub forecast_days: usize,
    pub analysis_end_date: Option<NaiveDate>,
    pub anchor_today: NaiveDate,
}

pub fn compute_demand_insights(input: DemandInsightsInput) -> DemandInsightsResponse {
    let forecast_output = predict_sales_with_patterns(
        &input.sales_history,
        input.forecast_days,
        input.analysis_end_date,
        input.anchor_today,
    );
    let sales_forecast = forecast_output.forecasts;
    let hourly_demand = analyze_hourly_demand(&input.hourly_distribution);
    let depletion_forecasts = forecast_depletion(
        &input.current_inventory,
        &input.recent_consumption,
        input.days_analyzed,
    );
    let bcg_highlights = compute_menu_engineering(&input.menu_raw_data);
    let reorder_recommendations = build_reorder_recommendations(&depletion_forecasts, 7);
    let dish_forecasts = predict_dish_demand(
        &input.menu_item_daily_history,
        &bcg_highlights,
        &sales_forecast,
        &forecast_output.weekday_patterns,
        input.days_analyzed,
        input.anchor_today,
    );
    let upcoming_reservations = build_reservation_prep_windows(&input.upcoming_reservations);
    let combo_opportunities = build_combo_opportunities(&input.co_ordered_pairs);
    let brief_signals = build_brief_signals(
        &sales_forecast,
        forecast_output.growth_trend_percentage,
        &hourly_demand,
        &depletion_forecasts,
        &reorder_recommendations,
        &upcoming_reservations,
        &combo_opportunities,
        &bcg_highlights,
    );

    let expected_tomorrow_sales = sales_forecast.first().map_or(0.0, |p| p.projected_revenue);
    let predicted_tomorrow_orders = sales_forecast.first().map_or(0, |p| p.predicted_orders);
    let seven_day_projected_revenue: f64 = sales_forecast.iter().map(|p| p.projected_revenue).sum();
    let seven_day_projected_orders: i64 = sales_forecast.iter().map(|p| p.predicted_orders).sum();

    DemandInsightsResponse {
        expected_tomorrow_sales: round_2(expected_tomorrow_sales),
        predicted_tomorrow_orders,
        seven_day_projected_revenue: round_2(seven_day_projected_revenue),
        seven_day_projected_orders,
        growth_trend_percentage: forecast_output.growth_trend_percentage,
        has_sales_history: !sales_forecast.is_empty(),
        has_hourly_data: !hourly_demand.is_empty(),
        has_consumption_history: depletion_forecasts.iter().any(|d| d.has_consumption),
        sales_forecast,
        weekday_patterns: forecast_output.weekday_patterns,
        hourly_demand,
        dish_forecasts,
        upcoming_reservations,
        depletion_forecasts,
        reorder_recommendations,
        combo_opportunities,
        bcg_highlights,
        brief_signals,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deseasonalized_forecast_and_weekday_patterns_work_with_14_days() {
        let start = NaiveDate::from_ymd_opt(2026, 10, 1).unwrap();
        let sales_history: Vec<DailySalesRow> = (0..16)
            .map(|i| DailySalesRow {
                date: start + Duration::days(i),
                sales: 1000.0 + (i as f64) * 50.0,
                orders: 20.0 + (i as f64),
            })
            .collect();

        let out = predict_sales_with_patterns(
            &sales_history,
            7,
            Some(start + Duration::days(15)),
            start + Duration::days(15),
        );

        assert_eq!(out.forecasts.len(), 7);
        assert_eq!(out.weekday_patterns.len(), 7);
        assert!(out.growth_trend_percentage > 0.0);
        assert!(out.forecasts[0].lower_bound <= out.forecasts[0].projected_revenue);
        assert!(out.forecasts[0].upper_bound >= out.forecasts[0].projected_revenue);
    }

    #[test]
    fn waste_aware_depletion_and_reorder_urgency_classify_correctly() {
        let inventory = vec![
            InventoryItemRow {
                id: 1,
                name: "Espresso Beans".to_string(),
                current_stock: 3.2,
                purchase_unit: "kg".to_string(),
                min_threshold: 5.0,
                reorder_quantity: 20.0,
                preferred_supplier: "Blue Tokai".to_string(),
                preferred_unit_cost: 950.0,
                last_purchase_unit_cost: 900.0,
            },
            InventoryItemRow {
                id: 2,
                name: "Oat Milk".to_string(),
                current_stock: 18.0,
                purchase_unit: "L".to_string(),
                min_threshold: 5.0,
                reorder_quantity: 12.0,
                preferred_supplier: String::new(),
                preferred_unit_cost: 0.0,
                last_purchase_unit_cost: 120.0,
            },
        ];
        let consumption = vec![
            ConsumptionRow {
                inventory_id: 1,
                consumed_qty: 16.0,
                waste_qty: 2.0,
            },
            ConsumptionRow {
                inventory_id: 2,
                consumed_qty: 20.0,
                waste_qty: 0.0,
            },
        ];

        let depletion = forecast_depletion(&inventory, &consumption, 10);
        assert_eq!(depletion[0].inventory_id, 1);
        assert!(depletion[0].is_urgent_reorder);
        assert_eq!(depletion[0].waste_consumed_qty, 2.0);
        assert_eq!(depletion[1].estimated_unit_cost, 120.0);

        let recs = build_reorder_recommendations(&depletion, 7);
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].urgency, ReorderUrgency::Critical);
        assert_eq!(recs[1].urgency, ReorderUrgency::Watch);
    }

    #[test]
    fn reservations_combos_and_brief_signals_aggregate_cleanly() {
        let reservations = vec![
            ReservationRawRow {
                date_iso: "2026-10-19".to_string(),
                hour_of_day: 9,
                reservation_count: 1,
                total_guests: 2,
            },
            ReservationRawRow {
                date_iso: "2026-10-19".to_string(),
                hour_of_day: 19,
                reservation_count: 2,
                total_guests: 8,
            },
        ];
        let prep = build_reservation_prep_windows(&reservations);
        assert_eq!(prep.len(), 1);
        assert_eq!(prep[0].morning_guests, 2);
        assert_eq!(prep[0].evening_guests, 8);
        assert_eq!(prep[0].total_guests, 10);

        let combos = build_combo_opportunities(&[CoOrderedPairRawRow {
            item_a_id: 1,
            item_a_name: "Cappuccino".to_string(),
            item_b_id: 2,
            item_b_name: "Croissant".to_string(),
            pair_orders: 10,
            item_a_orders: 20,
            item_b_orders: 15,
            item_a_avg_price: 180.0,
            item_b_avg_price: 160.0,
            already_in_combo: false,
        }]);
        assert_eq!(combos.len(), 1);
        assert_eq!(combos[0].support_pct, 40.0);
        assert_eq!(combos[0].combined_unit_price, 340.0);
    }
}
