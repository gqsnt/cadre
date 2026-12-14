//! Repeatable, development-only demo content. Running it twice changes nothing.
//!
//! Dates are relative to the first run (Europe/Paris): an overdue guitar loan from four days
//! ago, a tent booked for next week and a camera in repair at West Desk.

use cadre::{
    Error, PasswordHasher, Result, RuntimeScope, Tx, auth::PasswordHasherConfig, prelude::*,
};
use jiff::Timestamp;

use crate::{
    calendar,
    models::{
        Category, Condition, ConditionRecord, ItemModel, Loan, Location, LocationId, Maintenance,
        MaintenanceKind, MaintenanceStatus, Reservation, ReservationEvent, ReservationStatus, Role,
        Unit, User, UserId,
    },
};

/// Development password for every seeded account. Never used outside the seed command.
pub const DEMO_PASSWORD: &str = "borrow-demo-pass";

pub const ALICE: &str = "alice@borrow.test";
pub const BRUNO: &str = "bruno@borrow.test";
pub const EAST_STAFF: &str = "east@borrow.test";
pub const WEST_STAFF: &str = "west@borrow.test";

struct ModelSeed {
    slug: &'static str,
    name: &'static str,
    category: Category,
    summary: &'static str,
    specs: &'static str,
    kit: &'static str,
    drawing: &'static str,
    units: &'static [(&'static str, &'static str)],
}

const MODELS: &[ModelSeed] = &[
    ModelSeed {
        slug: "fieldcam-x100",
        name: "Fieldcam X100 mirrorless kit",
        category: Category::Camera,
        summary: "A light interchangeable-lens camera for weekends, events and first video projects.",
        specs: "Sensor: APS-C, 24 MP\nLens: 18–55 mm zoom\nVideo: 4K at 30 fps\nWeight: 520 g with battery",
        kit: "Camera body\n18–55 mm lens with hood\nTwo batteries and charger\n64 GB SD card\nPadded shoulder bag",
        drawing: "camera",
        units: &[
            ("east-desk", "CAM-E-01"),
            ("east-desk", "CAM-E-02"),
            ("west-desk", "CAM-W-01"),
        ],
    },
    ModelSeed {
        slug: "stagekeys-61",
        name: "StageKeys 61 keyboard",
        category: Category::Music,
        summary: "Sixty-one touch-sensitive keys, built-in speakers and a stand for practice or a small gig.",
        specs: "Keys: 61, velocity sensitive\nSpeakers: 2 × 6 W\nPower: mains adapter\nWeight: 4.1 kg",
        kit: "Keyboard\nX stand\nSustain pedal\nPower adapter\nSoft case",
        drawing: "keyboard",
        units: &[("east-desk", "KEY-E-01"), ("west-desk", "KEY-W-01")],
    },
    ModelSeed {
        slug: "parlor-guitar",
        name: "Parlor acoustic guitar",
        category: Category::Music,
        summary: "A small-bodied steel-string guitar that suits beginners and travel.",
        specs: "Body: parlor, spruce top\nScale: 610 mm\nStrings: light gauge steel\nWeight: 1.6 kg",
        kit: "Guitar\nGig bag\nClip-on tuner\nThree picks\nSpare string set",
        drawing: "guitar",
        units: &[("east-desk", "GTR-E-01")],
    },
    ModelSeed {
        slug: "ridge-2-tent",
        name: "Ridge 2 backpacking tent",
        category: Category::Camping,
        summary: "A freestanding two-person tent with two doors, tested on windy coastal weekends.",
        specs: "Sleeps: 2\nPacked weight: 1.9 kg\nSetup: freestanding, 2 poles\nRain rating: 3000 mm",
        kit: "Inner and fly\nTwo poles\nTwelve pegs and guy lines\nFootprint\nStuff sack",
        drawing: "tent",
        units: &[("west-desk", "TNT-W-01"), ("west-desk", "TNT-W-02")],
    },
    ModelSeed {
        slug: "trail-stove-kit",
        name: "Trail stove cook kit",
        category: Category::Camping,
        summary: "A canister stove with a nesting pot set for two. Gas canisters are not lent.",
        specs: "Burner: 2.6 kW canister\nPots: 1.2 L and 0.8 L\nBoil time: about 3.5 min per litre\nWeight: 640 g",
        kit: "Stove head\nTwo nesting pots\nPot grip\nWindscreen\nTwo sporks",
        drawing: "stove",
        units: &[("west-desk", "STV-W-01"), ("east-desk", "STV-E-01")],
    },
    ModelSeed {
        slug: "camp-lantern-pair",
        name: "Camp lantern pair",
        category: Category::Camping,
        summary: "Two rechargeable LED lanterns with a warm setting for tents and power cuts.",
        specs: "Output: 30–300 lumen\nRuntime: 8–60 h\nCharging: USB-C\nWeight: 2 × 180 g",
        kit: "Two lanterns\nUSB-C cable\nHanging hooks",
        drawing: "lantern",
        units: &[("east-desk", "LNT-E-01")],
    },
];

async fn location(
    tx: &mut Tx<'_>,
    slug: &str,
    name: &str,
    address: &str,
    hours: &str,
) -> Result<Location> {
    if let Some(found) = Location::filter(Location::fields().slug().eq(slug))
        .first()
        .exec(tx)
        .await?
    {
        return Ok(found);
    }
    Ok(Location::create()
        .slug(slug)
        .name(name)
        .address(address)
        .hours(hours)
        .exec(tx)
        .await?)
}

#[allow(clippy::too_many_arguments)]
async fn user(
    tx: &mut Tx<'_>,
    hash: &str,
    email: &str,
    name: &str,
    role: Role,
    desk: Option<LocationId>,
    member_ref: &str,
    now: Timestamp,
) -> Result<User> {
    if let Some(found) = User::filter(User::fields().email().eq(email))
        .first()
        .exec(tx)
        .await?
    {
        return Ok(found);
    }
    Ok(User::create()
        .email(email)
        .name(name)
        .password_hash(hash)
        .role(role)
        .desk_id(desk)
        .member_ref(member_ref)
        .created_at(now)
        .exec(tx)
        .await?)
}

async fn unit_by_serial(tx: &mut Tx<'_>, serial: &str) -> Result<Unit> {
    Unit::filter(Unit::fields().serial().eq(serial))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(|| Error::msg(format!("seed unit {serial} missing")))
}

async fn event(
    tx: &mut Tx<'_>,
    reservation: &Reservation,
    actor: Option<UserId>,
    kind: &str,
    detail: String,
    at: Timestamp,
) -> Result<()> {
    ReservationEvent::create()
        .reservation_id(reservation.id)
        .actor_id(actor)
        .kind(kind)
        .detail(detail)
        .created_at(at)
        .exec(tx)
        .await?;
    Ok(())
}

/// Installs the demo desks, catalog, accounts and loans once.
pub async fn seed(db: &mut Db) -> Result<()> {
    seed_with(db, &PasswordHasher::new(PasswordHasherConfig::default())?).await
}

/// Same as [`seed`] with an explicit hasher (tests use a fast one).
pub async fn seed_with(db: &mut Db, hasher: &PasswordHasher) -> Result<()> {
    let hash = hasher.hash_password(DEMO_PASSWORD).await?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let today = calendar::today(now);
    let east = location(
        &mut tx,
        "east-desk",
        "East Desk",
        "Market hall, 14 rue des Halles",
        "Tue–Sat 10:00–18:00",
    )
    .await?;
    let west = location(
        &mut tx,
        "west-desk",
        "West Desk",
        "Canal library annex, 3 quai de l'Ouest",
        "Tue–Sat 10:00–18:00",
    )
    .await?;
    let desk_for = |slug: &str| {
        if slug == "east-desk" {
            east.id
        } else {
            west.id
        }
    };

    let alice = user(
        &mut tx,
        &hash,
        ALICE,
        "Alice Martin",
        Role::Member,
        None,
        "M-100001",
        now,
    )
    .await?;
    let bruno = user(
        &mut tx,
        &hash,
        BRUNO,
        "Bruno Petit",
        Role::Member,
        None,
        "M-100002",
        now,
    )
    .await?;
    let east_staff = user(
        &mut tx,
        &hash,
        EAST_STAFF,
        "Elodie (East Desk)",
        Role::Staff,
        Some(east.id),
        "S-900001",
        now,
    )
    .await?;
    let west_staff = user(
        &mut tx,
        &hash,
        WEST_STAFF,
        "Wassim (West Desk)",
        Role::Staff,
        Some(west.id),
        "S-900002",
        now,
    )
    .await?;

    for m in MODELS {
        let model = match ItemModel::filter(ItemModel::fields().slug().eq(m.slug))
            .first()
            .exec(&mut tx)
            .await?
        {
            Some(model) => model,
            None => {
                ItemModel::create()
                    .slug(m.slug)
                    .name(m.name)
                    .category(m.category)
                    .summary(m.summary)
                    .specs(m.specs)
                    .kit(m.kit)
                    .drawing(m.drawing)
                    .exec(&mut tx)
                    .await?
            }
        };
        for (desk, serial) in m.units {
            if Unit::filter(Unit::fields().serial().eq(*serial))
                .first()
                .exec(&mut tx)
                .await?
                .is_some()
            {
                continue;
            }
            let location_id = desk_for(desk);
            let staff = if location_id == east.id {
                east_staff.id
            } else {
                west_staff.id
            };
            let unit = Unit::create()
                .model_id(model.id)
                .location_id(location_id)
                .serial(*serial)
                .condition(Condition::Good)
                .version(1)
                .created_at(now)
                .exec(&mut tx)
                .await?;
            ConditionRecord::create()
                .unit_id(unit.id)
                .loan_id(None)
                .event("added to inventory")
                .condition(Condition::Good)
                .note("Seeded demo unit")
                .staff_id(staff)
                .created_at(now)
                .exec(&mut tx)
                .await?;
        }
    }

    // A broken camera at West Desk with an open repair.
    let broken = unit_by_serial(&mut tx, "CAM-W-01").await?;
    if broken.condition == Condition::Good
        && Maintenance::filter(Maintenance::fields().unit_id().eq(broken.id))
            .first()
            .exec(&mut tx)
            .await?
            .is_none()
    {
        Unit::filter(Unit::fields().id().eq(broken.id))
            .update()
            .condition(Condition::Damaged)
            .version(broken.version + 1)
            .exec(&mut tx)
            .await?;
        Maintenance::create()
            .unit_id(broken.id)
            .location_id(west.id)
            .kind(MaintenanceKind::Repair)
            .status(MaintenanceStatus::Open)
            .start_date(calendar::add_days(today, -2).to_string())
            .end_date(None)
            .reason("Lens mount loose; sent for repair")
            .opened_by(west_staff.id)
            .closed_by(None)
            .closed_at(None)
            .created_at(now)
            .exec(&mut tx)
            .await?;
        ConditionRecord::create()
            .unit_id(broken.id)
            .loan_id(None)
            .event("damage reported")
            .condition(Condition::Damaged)
            .note("Lens mount loose; sent for repair")
            .staff_id(west_staff.id)
            .created_at(now)
            .exec(&mut tx)
            .await?;
    }

    // An overdue guitar loan at East Desk.
    if Reservation::filter(Reservation::fields().pickup_ref().eq("BR-DEM-001"))
        .first()
        .exec(&mut tx)
        .await?
        .is_none()
    {
        let guitar = unit_by_serial(&mut tx, "GTR-E-01").await?;
        let start = calendar::add_days(today, -4);
        let end = calendar::add_days(today, -1);
        let picked = calendar::local_instant(start, 11).map_err(Error::msg)?;
        let due = calendar::due_at(end).map_err(Error::msg)?;
        let reservation = Reservation::create()
            .member_id(bruno.id)
            .model_id(guitar.model_id)
            .location_id(east.id)
            .unit_id(Some(guitar.id))
            .start_date(start.to_string())
            .end_date(end.to_string())
            .pickup_deadline(calendar::pickup_deadline(start).map_err(Error::msg)?)
            .due_at(due)
            .pickup_ref("BR-DEM-001")
            .status(ReservationStatus::Collected)
            .note("")
            .version(2)
            .created_at(picked)
            .updated_at(picked)
            .exec(&mut tx)
            .await?;
        let loan = Loan::create()
            .reservation_id(reservation.id)
            .unit_id(guitar.id)
            .member_id(bruno.id)
            .location_id(east.id)
            .due_at(due)
            .checked_out_at(picked)
            .checked_out_by(east_staff.id)
            .returned_at(None)
            .returned_by(None)
            .return_condition(None)
            .exec(&mut tx)
            .await?;
        ConditionRecord::create()
            .unit_id(guitar.id)
            .loan_id(Some(loan.id))
            .event("checked out")
            .condition(Condition::Good)
            .note("Pickup BR-DEM-001")
            .staff_id(east_staff.id)
            .created_at(picked)
            .exec(&mut tx)
            .await?;
        event(
            &mut tx,
            &reservation,
            Some(bruno.id),
            "booked",
            "Reserved serial GTR-E-01 for pickup.".into(),
            picked,
        )
        .await?;
        event(
            &mut tx,
            &reservation,
            Some(east_staff.id),
            "collected",
            "Collected serial GTR-E-01 at East Desk.".into(),
            picked,
        )
        .await?;
    }

    // A future tent booking at West Desk.
    if Reservation::filter(Reservation::fields().pickup_ref().eq("BR-DEM-002"))
        .first()
        .exec(&mut tx)
        .await?
        .is_none()
    {
        let tent = unit_by_serial(&mut tx, "TNT-W-01").await?;
        let start = calendar::add_days(today, 7);
        let end = calendar::add_days(today, 9);
        let reservation = Reservation::create()
            .member_id(alice.id)
            .model_id(tent.model_id)
            .location_id(west.id)
            .unit_id(Some(tent.id))
            .start_date(start.to_string())
            .end_date(end.to_string())
            .pickup_deadline(calendar::pickup_deadline(start).map_err(Error::msg)?)
            .due_at(calendar::due_at(end).map_err(Error::msg)?)
            .pickup_ref("BR-DEM-002")
            .status(ReservationStatus::Booked)
            .note("")
            .version(1)
            .created_at(now)
            .updated_at(now)
            .exec(&mut tx)
            .await?;
        event(
            &mut tx,
            &reservation,
            Some(alice.id),
            "booked",
            "Reserved serial TNT-W-01 for pickup.".into(),
            now,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Entry point for the `borrow-seed` binary. Refuses to run in production.
pub async fn seed_demo(runtime: &RuntimeScope) -> Result<()> {
    runtime.require_non_production()?;
    let mut db = runtime.db()?;
    seed(&mut db).await
}
