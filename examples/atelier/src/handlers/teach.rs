//! Instructor dashboard, class roster, attendance and class cancellation.

use cadre::{FlashPayload, forms::FlashForm, prelude::*};
use garde::Validate;
use serde::Deserialize;
use topcoat::{
    router::error::{SeeOther, not_found},
    view::{BoxView, ViewExt, view},
};

use crate::{
    auth::{AtelierAuth, CancelClass, RecordAttendance, Studio, ViewRoster, ViewTeaching},
    booking,
    button::{ButtonSize, ButtonVariant, button_variants},
    catalog::{self, ListingFilter},
    error::domain_error,
    jobs::SendNotice,
    models::{BookingId, Instructor, Role, SessionId, SessionStatus, User, Workshop},
    routes::AppRoutes,
    time::local_range,
    views::{Field, availability, empty_state, input_field, layout},
};

pub fn teach(cx: &Cx, routes: AppRoutes, (mut db, auth): (Db, Auth<AtelierAuth>)) -> BoxView<'_> {
    let r = routes.clone();
    let a = auth;
    let body = view! {
        let identity = a.identity(cx)?;
        let _proof = identity.authorize_read(ViewTeaching, &Studio)?;
        let user = identity.user().clone();
        let profile = Instructor::filter(Instructor::fields().user_id().eq(Some(user.id))).first().exec(&mut db).await?;
        let now = now_utc(cx)?;
        let filter = ListingFilter {
            instructor: profile.as_ref().map(|p| p.id),
            include_past: true,
            include_cancelled: true,
            ..ListingFilter::default()
        };
        let all = if profile.is_none() && user.role != Role::Manager { Vec::new() } else { catalog::listings(&mut db, now, &filter).await? };
        let recent_cutoff = now.checked_sub(jiff::SignedDuration::from_hours(24 * 14))?;
        let (upcoming, past): (Vec<_>, Vec<_>) = all.into_iter().filter(|l| l.session.starts_at >= recent_cutoff).partition(|l| l.session.starts_at > now);
        let heading = match &profile { Some(p) => format!("Teaching · {}", p.name), None => "Teaching · all classes".to_owned() };
        let lede = if profile.is_some() { "Your classes. Open a class to see who is coming, take attendance once it starts, or cancel it with a reason." } else { "As a manager you can open any class roster." };
        <div class="flex flex-col gap-8">
            <header>
                <h1 class="text-3xl font-semibold">(heading)</h1>
                <p class="text-muted-foreground">(lede)</p>
            </header>
            for (title, list) in [("Coming up", upcoming), ("Last two weeks", past)] {
                <section>
                    <h2 class="mb-3 text-2xl font-semibold">(title)</h2>
                    if list.is_empty() {
                        (empty_state(cx, "Nothing here", "Classes you teach appear here once the studio schedules them.", None))
                    } else {
                        <ul class="flex flex-col gap-3">
                            for l in list {
                                let (label, badge) = availability(l.session.status, l.session.starts_at, now, l.seats);
                                let href = r.roster.url(l.session.id)?;
                                <li class="panel flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
                                    <div>
                                        <a href=(href) class="font-serif text-lg font-semibold">(l.workshop.title.clone())</a>
                                        <p class="text-sm">(local_range(l.session.starts_at, l.session.ends_at)) " · " (l.instructor.name.clone())</p>
                                    </div>
                                    <div class="flex flex-wrap items-center gap-2">
                                        <span class=(badge)>(label)</span>
                                        <span class="badge bg-foreground/5">(l.seats.confirmed) " / " (l.seats.capacity) " booked"</span>
                                    </div>
                                </li>
                            }
                        </ul>
                    }
                </section>
            }
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "Teaching", body)
}

#[derive(Deserialize, Validate)]
pub struct CancelClassForm {
    #[serde(default)]
    #[garde(length(min = 5, max = 300))]
    pub reason: String,
}

flash_fields!(CancelClassForm { reason => REASON });

pub fn roster(
    cx: &Cx,
    session_id: SessionId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<AtelierAuth>),
) -> BoxView<'_> {
    let r = routes.clone();
    let a = auth;
    let body = view! {
        let identity = a.identity(cx)?;
        let taught = catalog::taught_session(&mut db, session_id).await?.ok_or_else(not_found)?;
        let _proof = identity.authorize_read(ViewRoster, &taught)?;
        let session = taught.session.clone();
        let workshop = Workshop::filter(Workshop::fields().id().eq(session.workshop_id)).first().exec(&mut db).await?.ok_or_else(not_found)?;
        let instructor = Instructor::filter(Instructor::fields().id().eq(session.instructor_id)).first().exec(&mut db).await?.map(|i| i.name).unwrap_or_default();
        let now = now_utc(cx)?;
        let (confirmed, queue) = catalog::roster(&mut db, session.id).await?;
        let seats = catalog::seats_for(&mut db, &session).await?;
        let (label, badge) = availability(session.status, session.starts_at, now, seats);
        let mut people = Vec::new();
        let people: Vec<(crate::models::Booking, User)> = {
            for b in confirmed.into_iter().chain(queue.clone()) {
                if let Some(u) = User::filter(User::fields().id().eq(b.user_id)).first().exec(&mut db).await? {
                    people.push((b, u));
                }
            }
            people
        };
        let (seated, waiting): (Vec<_>, Vec<_>) = people.into_iter().partition(|(b, _)| b.status == crate::models::BookingStatus::Confirmed);
        let started = now >= session.starts_at;
        let scheduled = session.status == SessionStatus::Scheduled;
        let csrf = identity.csrf_token()?.to_owned();
        let flash = cx.flash();
        let reason = input_field(cx, Field::new("Reason shown to participants", CancelClassForm::REASON).kind("textarea").from_flash(&flash, "").hint("Everyone booked or waiting gets an email with this reason. Nobody is promoted."));
        let cancel_attrs = r.cancel_class.url(session.id)?.form_attrs();
        let edit = (identity.user().role == Role::Manager).then(|| r.edit_class.url(session.id)).transpose()?;
        let when = local_range(session.starts_at, session.ends_at);
        <div class="flex flex-col gap-8">
            <p><a href=(r.teach.url_static()) class="text-sm font-medium underline">"← Back to teaching"</a></p>
            <header class="flex flex-col gap-2">
                <h1 class="text-3xl font-semibold">"Roster · " (workshop.title.clone())</h1>
                <p>(when) " · " (workshop.location.clone()) " · with " (instructor)</p>
                <p class="flex flex-wrap gap-2"><span class=(badge)>(label)</span><span class="badge bg-foreground/5">(seats.confirmed) " of " (seats.capacity) " seats confirmed · " (seats.waiting) " waiting"</span></p>
                if let Some(reason) = session.cancel_reason.clone() { <p class="notice">"Cancelled: " (reason)</p> }
                if let Some(edit) = edit { <p><a href=(edit) class="text-sm underline">"Edit capacity, instructor or time"</a></p> }
            </header>
            <section aria-labelledby="seated">
                <h2 id="seated" class="mb-3 text-2xl font-semibold">"Confirmed"</h2>
                if seated.is_empty() {
                    <p class="text-muted-foreground">"Nobody has a seat yet."</p>
                } else {
                    <ol class="panel flex flex-col">
                        for (b, u) in seated {
                            let attend = r.attendance.url((session.id, b.id))?.form_attrs();
                            let attend2 = r.attendance.url((session.id, b.id))?.form_attrs();
                            let state = match b.attended { Some(true) => "Present", Some(false) => "Absent", None => "Not recorded" };
                            <li class="table-row">
                                <div><p class="font-semibold">(u.name)</p><p class="text-sm text-muted-foreground">(u.email)</p></div>
                                if started && scheduled {
                                    <div class="flex items-center gap-2">
                                        <span class="text-sm">(state)</span>
                                        <form (attend)><input type="hidden" name="_csrf" value=(csrf.clone())><input type="hidden" name="attended" value="true"><button type="submit" class=(button_variants(ButtonVariant::Secondary, ButtonSize::Sm))>"Present"</button></form>
                                        <form (attend2)><input type="hidden" name="_csrf" value=(csrf.clone())><input type="hidden" name="attended" value="false"><button type="submit" class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>"Absent"</button></form>
                                    </div>
                                } else {
                                    <p class="text-sm text-muted-foreground">"Attendance opens when the class starts."</p>
                                }
                            </li>
                        }
                    </ol>
                }
            </section>
            <section aria-labelledby="queue">
                <h2 id="queue" class="mb-3 text-2xl font-semibold">"Waiting list (promotion order)"</h2>
                if waiting.is_empty() {
                    <p class="text-muted-foreground">"Nobody is waiting."</p>
                } else {
                    <ol class="panel flex list-decimal flex-col pl-8">
                        for (_, u) in waiting { <li class="py-2"><span class="font-semibold">(u.name)</span> " · " <span class="text-sm text-muted-foreground">(u.email)</span></li> }
                    </ol>
                }
            </section>
            if scheduled && !started {
                <section aria-labelledby="cancel" class="panel border-destructive/40">
                    <h2 id="cancel" class="mb-2 text-xl font-semibold">"Cancel this class"</h2>
                    <form (cancel_attrs) class="flex flex-col gap-3">
                        <input type="hidden" name="_csrf" value=(csrf.clone())>
                        (reason)
                        <button type="submit" class=(button_variants(ButtonVariant::Destructive, ButtonSize::Md))>"Cancel class and inform everyone"</button>
                    </form>
                </section>
            }
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "Roster", body)
}

#[derive(Deserialize, Validate)]
pub struct AttendanceForm {
    #[garde(skip)]
    pub attended: bool,
}

pub async fn attendance(
    cx: &Cx,
    (session_id, booking_id): (SessionId, BookingId),
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<AtelierAuth>),
    ValidatedForm(form): ValidatedForm<AttendanceForm>,
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let mut tx = db.begin().await?;
    let taught = catalog::taught_session(&mut tx, session_id)
        .await?
        .ok_or_else(not_found)?;
    let proof = identity
        .authorize_in(&mut tx, RecordAttendance, &taught)
        .await?;
    let outcome = booking::record_attendance(
        &mut tx,
        &proof.resource().session,
        booking_id,
        form.attended,
    )
    .await;
    let message = match outcome {
        Ok(()) => {
            tx.commit().await?;
            "Attendance saved.".to_owned()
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
        routes.roster.url(session_id)?,
        FlashPayload::message(message),
    )
    .await
}

pub async fn cancel_class(
    cx: &Cx,
    session_id: SessionId,
    routes: AppRoutes,
    (mut db, auth, notices): (Db, Auth<AtelierAuth>, Job<SendNotice>),
    form: FlashForm<CancelClassForm>,
) -> Result<SeeOther> {
    let back = routes.roster.url(session_id)?;
    let form = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => return Flash::redirect_invalid(cx, back, invalid).await,
    };
    let identity = auth.identity(cx)?;
    let mut tx = db.begin().await?;
    let taught = catalog::taught_session(&mut tx, session_id)
        .await?
        .ok_or_else(not_found)?;
    let proof = identity.authorize_in(&mut tx, CancelClass, &taught).await?;
    let outcome = booking::cancel_class(
        &mut tx,
        &notices,
        &proof.resource().session,
        form.reason.trim(),
    )
    .await;
    let message = match outcome {
        Ok(informed) => {
            tx.commit().await?;
            format!("Class cancelled. {informed} participant(s) will be informed by email.")
        }
        Err(err) => {
            drop(tx);
            match domain_error(&err) {
                Some(refusal) => refusal.message(),
                None => return Err(err),
            }
        }
    };
    Flash::put_redirect(cx, back, FlashPayload::message(message)).await
}
