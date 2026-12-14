//! Member actions: reserve, queue, cancel, and the bookings and mailbox pages.

use cadre::{FlashPayload, forms::FlashForm, prelude::*};
use garde::Validate;
use serde::Deserialize;
use topcoat::{
    router::error::{SeeOther, not_found},
    view::{BoxView, ViewExt, view},
};

use crate::{
    auth::{AtelierAuth, BookSeat, ChangeOwnBooking},
    booking,
    button::{ButtonSize, ButtonVariant, button_variants},
    catalog,
    error::domain_error,
    handlers::public::SelectedQuery,
    jobs::SendNotice,
    models::{
        Booking, BookingId, BookingStatus, ClassSession, MailboxMessage, SessionId, SessionStatus,
        Workshop,
    },
    routes::AppRoutes,
    time::{local_day, local_range},
    views::{empty_state, layout},
};

type MemberDeps = (Db, Auth<AtelierAuth>, Job<SendNotice>);

/// Where to send the member back after acting on a class.
async fn workshop_url(
    db: &mut Db,
    routes: &AppRoutes,
    session: &ClassSession,
) -> Result<RouteUrl<Get>> {
    let workshop = Workshop::filter(Workshop::fields().id().eq(session.workshop_id))
        .first()
        .exec(db)
        .await?
        .ok_or_else(not_found)?;
    routes
        .workshop
        .url(workshop.slug)?
        .with_query(&SelectedQuery {
            selected: Some(session.id),
        })
}

pub async fn reserve(
    cx: &Cx,
    session_id: SessionId,
    routes: AppRoutes,
    (mut db, auth, notices): MemberDeps,
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let mut tx = db.begin().await?;
    let taught = catalog::taught_session(&mut tx, session_id)
        .await?
        .ok_or_else(not_found)?;
    let proof = identity.authorize_in(&mut tx, BookSeat, &taught).await?;
    let outcome = booking::reserve(&mut tx, &notices, &taught.session, proof.user().id).await;
    match outcome {
        Ok(_) => {
            tx.commit().await?;
            Flash::put_redirect(
                cx,
                routes.bookings.url_static(),
                FlashPayload::message(
                    "Seat confirmed. A confirmation is on its way to your mailbox.",
                ),
            )
            .await
        }
        Err(err) => {
            drop(tx);
            let Some(refusal) = domain_error(&err) else {
                return Err(err);
            };
            let back = workshop_url(&mut db, &routes, &taught.session).await?;
            Flash::put_redirect(cx, back, FlashPayload::message(refusal.message())).await
        }
    }
}

fn must_consent(value: &bool, _: &()) -> garde::Result {
    if *value {
        Ok(())
    } else {
        Err(garde::Error::new(
            "Tick the box to agree to automatic booking when a seat opens.",
        ))
    }
}

#[derive(Deserialize, Validate)]
pub struct WaitlistForm {
    #[serde(default)]
    #[garde(custom(must_consent))]
    pub auto_promote: bool,
}

flash_fields!(WaitlistForm {
    auto_promote => AUTO_PROMOTE = Some(auto_promote.to_string()),
});

pub async fn waitlist(
    cx: &Cx,
    session_id: SessionId,
    routes: AppRoutes,
    (mut db, auth, _notices): MemberDeps,
    form: FlashForm<WaitlistForm>,
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let session = ClassSession::filter(ClassSession::fields().id().eq(session_id))
        .first()
        .exec(&mut db)
        .await?
        .ok_or_else(not_found)?;
    let back = workshop_url(&mut db, &routes, &session).await?;
    if let Err(invalid) = form.validate() {
        return Flash::redirect_invalid(cx, back, invalid).await;
    }
    let mut tx = db.begin().await?;
    let taught = catalog::taught_session(&mut tx, session_id)
        .await?
        .ok_or_else(not_found)?;
    let proof = identity.authorize_in(&mut tx, BookSeat, &taught).await?;
    match booking::join_waitlist(&mut tx, &taught.session, proof.user().id).await {
        Ok((_, position)) => {
            tx.commit().await?;
            Flash::put_redirect(
                cx,
                routes.bookings.url_static(),
                FlashPayload::message(format!(
                    "You are number {position} on the waiting list. If a seat opens we book it for you and email you."
                )),
            )
            .await
        }
        Err(err) => {
            drop(tx);
            let Some(refusal) = domain_error(&err) else {
                return Err(err);
            };
            Flash::put_redirect(cx, back, FlashPayload::message(refusal.message())).await
        }
    }
}

async fn release(
    cx: &Cx,
    booking_id: BookingId,
    routes: &AppRoutes,
    (mut db, auth, notices): MemberDeps,
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let mut tx = db.begin().await?;
    let row = Booking::filter(Booking::fields().id().eq(booking_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = identity
        .authorize_in(&mut tx, ChangeOwnBooking, &row)
        .await?;
    let message = match booking::release(&mut tx, &notices, proof.resource()).await {
        Ok(BookingStatus::Left) => {
            tx.commit().await?;
            "You left the waiting list.".to_owned()
        }
        Ok(_) => {
            tx.commit().await?;
            "Booking cancelled. Your seat went to the next person waiting, if anyone was."
                .to_owned()
        }
        Err(err) => {
            drop(tx);
            match domain_error(&err) {
                Some(refusal) => refusal.message(),
                None => return Err(err),
            }
        }
    };
    Flash::put_redirect(
        cx,
        routes.bookings.url_static(),
        FlashPayload::message(message),
    )
    .await
}

pub async fn cancel_booking(
    cx: &Cx,
    booking_id: BookingId,
    routes: AppRoutes,
    deps: MemberDeps,
) -> Result<SeeOther> {
    release(cx, booking_id, &routes, deps).await
}

pub async fn leave_queue(
    cx: &Cx,
    booking_id: BookingId,
    routes: AppRoutes,
    deps: MemberDeps,
) -> Result<SeeOther> {
    release(cx, booking_id, &routes, deps).await
}

struct BookingRow {
    booking: Booking,
    session: ClassSession,
    workshop: Workshop,
    instructor: String,
    position: Option<usize>,
}

pub fn bookings(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<AtelierAuth>),
) -> BoxView<'_> {
    let r = routes.clone();
    let a = auth;
    let body = view! {
        let identity = a.identity(cx)?;
        let csrf = identity.csrf_token()?.to_owned();
        let now = now_utc(cx)?;
        let rows: Vec<BookingRow> = {
            let mine = Booking::filter(Booking::fields().user_id().eq(identity.user().id)).exec(&mut db).await?;
            let workshops = catalog::workshops_by_id(&mut db).await?;
            let instructors = catalog::instructors_by_id(&mut db).await?;
            let mut rows = Vec::new();
            for booking in mine {
                let Some(session) = ClassSession::filter(ClassSession::fields().id().eq(booking.session_id)).first().exec(&mut db).await? else { continue };
                let Some(workshop) = workshops.get(&session.workshop_id).cloned() else { continue };
                let instructor = instructors.get(&session.instructor_id).map(|i| i.name.clone()).unwrap_or_default();
                let position = if booking.status == BookingStatus::Waiting {
                    let (_, queue) = catalog::roster(&mut db, session.id).await?;
                    queue.iter().position(|q| q.id == booking.id).map(|p| p + 1)
                } else { None };
                rows.push(BookingRow { booking, session, workshop, instructor, position });
            }
            rows.sort_by_key(|row| row.session.starts_at);
            rows
        };
        let (upcoming, rest): (Vec<BookingRow>, Vec<BookingRow>) = rows.into_iter().partition(|row| row.booking.status == BookingStatus::Confirmed && row.session.starts_at > now);
        let (waiting, past): (Vec<BookingRow>, Vec<BookingRow>) = rest.into_iter().partition(|row| row.booking.status == BookingStatus::Waiting && row.session.starts_at > now);
        let past: Vec<BookingRow> = past.into_iter().rev().collect();
        let next = upcoming.first().map(|row| format!("Next: {} · {}", row.workshop.title, local_day(row.session.starts_at)));
        let summary = format!("{} upcoming · {} waiting", upcoming.len(), waiting.len());
        let upcoming_views: Vec<BoxView<'_>> = upcoming.into_iter().map(|row| booking_card(cx, &r, row, &csrf, now)).collect();
        let waiting_views: Vec<BoxView<'_>> = waiting.into_iter().map(|row| booking_card(cx, &r, row, &csrf, now)).collect();
        let past_views: Vec<BoxView<'_>> = past.into_iter().take(20).map(|row| booking_card(cx, &r, row, &csrf, now)).collect();
        <div class="flex flex-col gap-8">
            <div aria-label="Booking summary" class="sticky top-0 z-10 -mx-4 flex flex-wrap items-center justify-between gap-2 border-b border-border bg-background/95 px-4 py-3 md:static md:mx-0 md:rounded-2xl md:border md:bg-card">
                <p class="font-semibold">(summary)</p>
                if let Some(next) = next { <p class="text-sm text-muted-foreground">(next)</p> }
            </div>
            <h1 class="text-3xl font-semibold">"My bookings"</h1>
            <section aria-labelledby="upcoming">
                <h2 id="upcoming" class="mb-3 text-2xl font-semibold">"Upcoming"</h2>
                if upcoming_views.is_empty() {
                    (empty_state(cx, "No seats booked yet", "Pick a date in the programme. Classes are free and small.", Some((r.workshops.url_static().to_string(), "Browse the programme"))))
                } else { <ul class="flex flex-col gap-3">for v in upcoming_views { (v) }</ul> }
            </section>
            <section aria-labelledby="waiting">
                <h2 id="waiting" class="mb-3 text-2xl font-semibold">"Waiting lists"</h2>
                if waiting_views.is_empty() {
                    <p class="text-muted-foreground">"You are not waiting for any class. When a class is full you can join its waiting list from the workshop page."</p>
                } else { <ul class="flex flex-col gap-3">for v in waiting_views { (v) }</ul> }
            </section>
            <section aria-labelledby="past">
                <h2 id="past" class="mb-3 text-2xl font-semibold">"Past and closed"</h2>
                if past_views.is_empty() {
                    <p class="text-muted-foreground">"Nothing here yet."</p>
                } else { <ul class="flex flex-col gap-3">for v in past_views { (v) }</ul> }
            </section>
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "My bookings", body)
}

fn booking_card<'a>(
    cx: &'a Cx,
    r: &AppRoutes,
    row: BookingRow,
    csrf: &str,
    now: jiff::Timestamp,
) -> BoxView<'a> {
    let BookingRow {
        booking,
        session,
        workshop,
        instructor,
        position,
    } = row;
    let href = r
        .workshop
        .url(workshop.slug.clone())
        .map(|u| u.to_string())
        .unwrap_or_default();
    let when = local_range(session.starts_at, session.ends_at);
    let open = session.status == SessionStatus::Scheduled && now < session.starts_at;
    let status = match (booking.status, session.status) {
        (BookingStatus::Confirmed, _) if now >= session.starts_at => match booking.attended {
            Some(true) => "Attended".to_owned(),
            Some(false) => "Marked absent".to_owned(),
            None => "Held".to_owned(),
        },
        (BookingStatus::Waiting, _) if now >= session.starts_at => {
            "Class started before a seat opened".to_owned()
        }
        (BookingStatus::Waiting, _) => format!(
            "Waiting · number {} in the queue · automatic booking on",
            position.unwrap_or(0)
        ),
        (status, _) => status.label().to_owned(),
    };
    let badge = match booking.status {
        BookingStatus::Confirmed => "badge badge-open",
        BookingStatus::Waiting => "badge badge-few",
        BookingStatus::ClassCancelled => "badge badge-cancelled",
        _ => "badge badge-full",
    };
    let reason = (booking.status == BookingStatus::ClassCancelled)
        .then(|| session.cancel_reason.clone().unwrap_or_default());
    let action = if !open {
        None
    } else if booking.status == BookingStatus::Confirmed {
        r.cancel_booking
            .url(booking.id)
            .ok()
            .map(|u| (u.form_attrs(), "Cancel my seat"))
    } else if booking.status == BookingStatus::Waiting {
        r.leave_queue
            .url(booking.id)
            .ok()
            .map(|u| (u.form_attrs(), "Leave the waiting list"))
    } else {
        None
    };
    let csrf = csrf.to_owned();
    let title = workshop.title;
    view! {
        <li class="panel flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
            <div class="flex flex-col gap-1">
                <a href=(href) class="font-serif text-lg font-semibold">(title)</a>
                <p class="text-sm">(when) " · with " (instructor)</p>
                <p><span class=(badge)>(status)</span></p>
                if let Some(reason) = reason { <p class="text-sm">"Reason: " (reason)</p> }
            </div>
            if let Some((attrs, label)) = action {
                <form (attrs)>
                    <input type="hidden" name="_csrf" value=(csrf)>
                    <button type="submit" class=(button_variants(ButtonVariant::Outline, ButtonSize::Md))>(label)</button>
                </form>
            }
        </li>
    }
    .boxed()
}

pub fn mailbox(cx: &Cx, routes: AppRoutes, (mut db, auth): (Db, Auth<AtelierAuth>)) -> BoxView<'_> {
    let r = routes.clone();
    let a = auth;
    let body = view! {
        let identity = a.identity(cx)?;
        let messages = MailboxMessage::filter(MailboxMessage::fields().user_id().eq(identity.user().id))
            .order_by(MailboxMessage::fields().id().desc())
            .exec(&mut db).await?;
        let address = identity.user().email.clone();
        <div class="flex flex-col gap-6">
            <header>
                <h1 class="text-3xl font-semibold">"Mailbox"</h1>
                <p class="text-muted-foreground">"Local delivery for " (address) ". Atelier never sends real email; confirmations, promotions, cancellations and reminders arrive here once the worker has run."</p>
            </header>
            if messages.is_empty() {
                (empty_state(cx, "No messages yet", "Book a class and your confirmation will appear here after the worker delivers it.", Some((r.workshops.url_static().to_string(), "Browse the programme"))))
            } else {
                <ul class="flex flex-col gap-4">
                    for m in messages {
                        <li class="panel">
                            <article>
                                <header class="mb-2 flex flex-wrap justify-between gap-2">
                                    <h2 class="font-serif text-lg font-semibold">(m.subject)</h2>
                                    <p class="text-sm text-muted-foreground"><time datetime=(m.sent_at.to_string())>(crate::time::local_day_time(m.sent_at)) " Paris"</time></p>
                                </header>
                                <p class="whitespace-pre-line text-sm">(m.body)</p>
                            </article>
                        </li>
                    }
                </ul>
            }
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "Mailbox", body)
}
