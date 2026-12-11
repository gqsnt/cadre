use cadre::{Error, Result};
use jiff::{Timestamp, tz::TimeZone};
use toasty::Executor;

use crate::{DailyMetric, Invoice, InvoiceStatus, Shipment, TenantId};

pub(crate) fn utc_midnight(now: Timestamp) -> Result<Timestamp> {
    Ok(now
        .to_zoned(TimeZone::UTC)
        .date()
        .at(0, 0, 0, 0)
        .to_zoned(TimeZone::UTC)?
        .timestamp())
}

pub(crate) async fn write_daily_metric(
    main: &mut dyn Executor,
    analytics: &mut dyn Executor,
    tenant_id: TenantId,
    start: Timestamp,
    end: Timestamp,
) -> Result<()> {
    let shipments = Shipment::fields();
    let invoices = Invoice::fields();
    let metrics = DailyMetric::fields();
    let day = start.to_zoned(TimeZone::UTC).date().to_string();
    let shipment_count = Shipment::filter(shipments.tenant_id().eq(tenant_id))
        .filter(shipments.created_at().ge(start))
        .filter(shipments.created_at().lt(end))
        .count()
        .exec(main)
        .await?;
    let paid = Invoice::filter(invoices.tenant_id().eq(tenant_id))
        .filter(invoices.status().eq(InvoiceStatus::Paid))
        .filter(invoices.created_at().ge(start))
        .filter(invoices.created_at().lt(end))
        .select(invoices.total_cents())
        .exec(main)
        .await?;
    let revenue_cents = paid
        .into_iter()
        .try_fold(0i64, i64::checked_add)
        .ok_or_else(|| Error::msg("daily revenue exceeds signed i64 range"))?;
    let shipment_count = i64::try_from(shipment_count)?;

    if let Some(mut metric) = DailyMetric::filter(metrics.tenant_id().eq(tenant_id))
        .filter(metrics.day().eq(day.as_str()))
        .first()
        .exec(analytics)
        .await?
    {
        metric
            .update()
            .shipment_count(shipment_count)
            .revenue_cents(revenue_cents)
            .exec(analytics)
            .await?;
    } else {
        DailyMetric::create()
            .tenant_id(tenant_id)
            .day(day)
            .shipment_count(shipment_count)
            .revenue_cents(revenue_cents)
            .exec(analytics)
            .await?;
    }
    Ok(())
}
