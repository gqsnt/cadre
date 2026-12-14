//! Repeatable, non-production demo content dated relative to the injected clock.

use cadre::{PasswordHasher, Result, RuntimeScope, Tx, auth::PasswordHasherConfig};
use jiff::{SignedDuration, Timestamp, ToSpan, civil::Weekday};

use crate::{
    models::{
        Booking, BookingStatus, ClassSession, Discipline, Instructor, InstructorId, Level, Role,
        SessionId, SessionStatus, User, UserId, Workshop, WorkshopId, active_slot,
    },
    time::{local_date, parse_local},
};

/// Shared password for every synthetic demo account. Development and tests only.
pub const DEMO_PASSWORD: &str = "atelier-demo-2026";

pub const MANAGER_EMAIL: &str = "claire@atelier.test";
pub const MINA_EMAIL: &str = "mina@atelier.test";
pub const JULES_EMAIL: &str = "jules@atelier.test";
pub const MEMBER_EMAILS: [&str; 4] = [
    "ana@atelier.test",
    "ben@atelier.test",
    "chloe@atelier.test",
    "dev@atelier.test",
];

/// Installs the demo studio once. Returns `false` when it was already present.
pub async fn seed_demo(runtime: &RuntimeScope) -> Result<bool> {
    runtime.require_non_production()?;
    let hasher = PasswordHasher::new(PasswordHasherConfig::default())?;
    let hash = hasher.hash_password(DEMO_PASSWORD).await?;
    let mut db = runtime.db()?;
    let mut tx = db.begin().await?;
    let created = seed_with(&mut tx, &hash).await?;
    tx.commit().await?;
    Ok(created)
}

struct Seeder<'a, 'b> {
    tx: &'a mut Tx<'b>,
    hash: &'a str,
    now: Timestamp,
}

impl Seeder<'_, '_> {
    async fn user(&mut self, email: &str, name: &str, role: Role) -> Result<UserId> {
        Ok(User::create()
            .email(email)
            .name(name)
            .password_hash(self.hash)
            .role(role)
            .created_at(self.now)
            .exec(&mut *self.tx)
            .await?
            .id)
    }

    async fn instructor(
        &mut self,
        slug: &str,
        name: &str,
        craft: &str,
        bio: &str,
        user: Option<UserId>,
    ) -> Result<InstructorId> {
        Ok(Instructor::create()
            .slug(slug)
            .name(name)
            .craft(craft)
            .bio(bio)
            .user_id(user)
            .exec(&mut *self.tx)
            .await?
            .id)
    }

    #[allow(clippy::too_many_arguments)]
    async fn workshop(
        &mut self,
        slug: &str,
        title: &str,
        discipline: Discipline,
        level: Level,
        minutes: i64,
        summary: &str,
        materials: &str,
        access: &str,
        location: &str,
    ) -> Result<(WorkshopId, i64)> {
        let w = Workshop::create()
            .slug(slug)
            .title(title)
            .discipline(discipline)
            .level(level)
            .duration_minutes(minutes)
            .summary(summary)
            .materials(materials)
            .access(access)
            .location(location)
            .exec(&mut *self.tx)
            .await?;
        Ok((w.id, minutes))
    }

    async fn class(
        &mut self,
        (workshop, minutes): (WorkshopId, i64),
        instructor: InstructorId,
        start: Timestamp,
        capacity: i64,
    ) -> Result<SessionId> {
        Ok(ClassSession::create()
            .workshop_id(workshop)
            .instructor_id(instructor)
            .starts_at(start)
            .ends_at(start + SignedDuration::from_mins(minutes))
            .capacity(capacity)
            .status(SessionStatus::Scheduled)
            .cancel_reason(None)
            .version(1)
            .exec(&mut *self.tx)
            .await?
            .id)
    }

    async fn book(
        &mut self,
        session: SessionId,
        user: UserId,
        status: BookingStatus,
        joined_ago_mins: i64,
        attended: Option<bool>,
    ) -> Result<()> {
        let joined = self.now - SignedDuration::from_mins(joined_ago_mins);
        Booking::create()
            .session_id(session)
            .user_id(user)
            .status(status)
            .active_slot(status.is_active().then(|| active_slot(session, user)))
            .auto_promote(status == BookingStatus::Waiting)
            .joined_at(joined)
            .confirmed_at((status == BookingStatus::Confirmed).then_some(joined))
            .closed_at((!status.is_active()).then_some(self.now))
            .attended(attended)
            .reminder_queued_at(None)
            .exec(&mut *self.tx)
            .await?;
        Ok(())
    }
}

/// Paris wall-clock time `days` after `anchor` (a Paris calendar date).
fn at(anchor: jiff::civil::Date, days: i64, hhmm: &str) -> Result<Timestamp> {
    let date = anchor.checked_add(days.days())?;
    parse_local(&date.to_string(), hhmm)
        .map_err(|e| cadre::Error::msg(format!("seed time {date} {hhmm}: {e:?}")))
}

/// Writes the demo studio inside `tx`, dated relative to `tx.now_utc()`.
pub async fn seed_with(tx: &mut Tx<'_>, password_hash: &str) -> Result<bool> {
    if User::filter(User::fields().email().eq(MANAGER_EMAIL))
        .first()
        .exec(&mut *tx)
        .await?
        .is_some()
    {
        return Ok(false);
    }
    let now = tx.now_utc();
    let mut s = Seeder {
        tx,
        hash: password_hash,
        now,
    };

    s.user(MANAGER_EMAIL, "Claire Dubois", Role::Manager)
        .await?;
    let mina_user = s.user(MINA_EMAIL, "Mina Okafor", Role::Instructor).await?;
    let jules_user = s
        .user(JULES_EMAIL, "Jules Marchand", Role::Instructor)
        .await?;
    let ana = s.user(MEMBER_EMAILS[0], "Ana Lima", Role::Member).await?;
    let ben = s.user(MEMBER_EMAILS[1], "Ben Carter", Role::Member).await?;
    let chloe = s
        .user(MEMBER_EMAILS[2], "Chloé Martin", Role::Member)
        .await?;
    let dev = s.user(MEMBER_EMAILS[3], "Dev Patel", Role::Member).await?;

    let mina = s.instructor("mina-okafor", "Mina Okafor", "Ceramicist", "Mina throws functional stoneware in the studio's back room and has taught beginners for eight years. Expect clay on your sleeves and a lot of laughing at wobbly first pots.", Some(mina_user)).await?;
    let jules = s.instructor("jules-marchand", "Jules Marchand", "Woodworker and photographer", "Jules restores furniture by day and photographs the 11th arrondissement by night. Classes are hands-on from the first minute.", Some(jules_user)).await?;
    let ines = s.instructor("ines-laurent", "Inès Laurent", "Baker", "Inès bakes for the market on rue de Charonne and shares her sourdough routine with anyone who will listen.", None).await?;

    let studio = "Atelier, 14 rue des Potiers, 75011 Paris";
    let wheel = s.workshop("wheel-basics", "Wheel basics", Discipline::Ceramics, Level::Beginner, 150,
        "Centre clay on the wheel, open it up and pull your first walls. You leave with two pots to be fired and glazed by the studio.",
        "Clay, tools and aprons provided. Wear clothes that can get muddy; short nails help.",
        "Ground floor, step-free entrance. Wheels can be adjusted for seated use.", studio).await?;
    let hand = s
        .workshop(
            "hand-building",
            "Hand-building with clay",
            Discipline::Ceramics,
            Level::Beginner,
            120,
            "Pinch, coil and slab techniques to make a small planter or cup without a wheel.",
            "Everything provided.",
            "Ground floor, step-free. Seated work at a large table.",
            studio,
        )
        .await?;
    let portraits = s
        .workshop(
            "street-portraits",
            "Street portraits",
            Discipline::Photography,
            Level::Intermediate,
            120,
            "Approach strangers kindly, read light on the street and edit a short series together.",
            "Bring any camera or phone with a charged battery.",
            "Includes a 1 km walk on even pavements; benches along the route.",
            "Meet at the studio, then rue Oberkampf",
        )
        .await?;
    let spoon = s.workshop("spoon-carving", "Spoon carving", Discipline::Woodworking, Level::Beginner, 180,
        "Carve a cooking spoon from green birch with a straight knife and a hook knife. Safe grips first.",
        "Wood, knives and cut-resistant gloves provided.", "Workshop is in the courtyard building, two steps at the door; a ramp is available on request.", "Atelier courtyard workshop").await?;
    let bread = s.workshop("sourdough-at-home", "Sourdough at home", Discipline::Cooking, Level::Beginner, 150,
        "Feed a starter, shape a loaf and bake it. Take home a jar of starter and a printed schedule.",
        "Bring an apron and a tea towel. Contains gluten.", "Ground floor kitchen, step-free, counters at two heights.", studio).await?;

    let today = local_date(now);
    let sat = today.nth_weekday(1, Weekday::Saturday)?;
    let sat_offset = (sat - today).get_days() as i64;

    // The walkthrough class: Saturday morning wheel basics with exactly one seat left.
    let wheel_sat_am = s
        .class(wheel, mina, at(today, sat_offset, "10:00")?, 4)
        .await?;
    s.book(wheel_sat_am, ben, BookingStatus::Confirmed, 600, None)
        .await?;
    s.book(wheel_sat_am, chloe, BookingStatus::Confirmed, 500, None)
        .await?;
    s.book(wheel_sat_am, dev, BookingStatus::Confirmed, 400, None)
        .await?;
    // A full afternoon class with a waiting list.
    let wheel_sat_pm = s
        .class(wheel, mina, at(today, sat_offset, "14:30")?, 3)
        .await?;
    s.book(wheel_sat_pm, ana, BookingStatus::Confirmed, 900, None)
        .await?;
    s.book(wheel_sat_pm, ben, BookingStatus::Confirmed, 800, None)
        .await?;
    s.book(wheel_sat_pm, chloe, BookingStatus::Confirmed, 700, None)
        .await?;
    s.book(wheel_sat_pm, dev, BookingStatus::Waiting, 300, None)
        .await?;

    s.class(portraits, jules, at(today, sat_offset, "11:00")?, 5)
        .await?;
    s.class(bread, ines, at(today, sat_offset, "16:00")?, 6)
        .await?;
    let hand_sun = s
        .class(hand, mina, at(today, sat_offset + 1, "10:00")?, 6)
        .await?;
    s.book(hand_sun, ana, BookingStatus::Confirmed, 200, None)
        .await?;
    // Tomorrow evening: inside the 24-hour reminder window.
    let soon = s.class(portraits, jules, at(today, 1, "18:00")?, 5).await?;
    s.book(soon, ana, BookingStatus::Confirmed, 1000, None)
        .await?;
    s.class(spoon, jules, at(today, sat_offset + 3, "18:30")?, 4)
        .await?;
    // A cancelled class.
    let flooded = s
        .class(spoon, jules, at(today, sat_offset + 5, "18:30")?, 4)
        .await?;
    s.book(flooded, ben, BookingStatus::ClassCancelled, 1200, None)
        .await?;
    let fl = ClassSession::filter(ClassSession::fields().id().eq(flooded))
        .first()
        .exec(&mut *s.tx)
        .await?;
    if let Some(fl) = fl {
        ClassSession::filter(ClassSession::fields().id().eq(fl.id))
            .update()
            .status(SessionStatus::Cancelled)
            .cancel_reason(Some(
                "The courtyard workshop is closed for a plumbing repair.".to_owned(),
            ))
            .exec(&mut *s.tx)
            .await?;
    }
    // Later weeks, for pagination and the date filter.
    for week in 1..=2 {
        let base = sat_offset + 7 * week;
        s.class(wheel, mina, at(today, base, "10:00")?, 4).await?;
        s.class(bread, ines, at(today, base, "16:00")?, 6).await?;
        s.class(spoon, jules, at(today, base - 2, "18:30")?, 4)
            .await?;
    }
    // Past classes with attendance.
    let past = s.class(hand, mina, at(today, -3, "10:00")?, 6).await?;
    s.book(past, ana, BookingStatus::Confirmed, 8000, Some(true))
        .await?;
    s.book(past, ben, BookingStatus::Confirmed, 7000, Some(false))
        .await?;
    let past_bread = s.class(bread, ines, at(today, -7, "16:00")?, 6).await?;
    s.book(
        past_bread,
        chloe,
        BookingStatus::Confirmed,
        12000,
        Some(true),
    )
    .await?;
    Ok(true)
}
