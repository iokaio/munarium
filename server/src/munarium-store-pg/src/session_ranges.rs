// SPDX-License-Identifier: Apache-2.0
//! Ranges of `session_turns` by time.
//!
//! A session ID is `ses-` and a UUIDv7, so it begins with the time at which the
//! session started. The table is partitioned by the ID: all turns of a session
//! are in one range, and its primary key stays as it was.
//!
//! The newest range has no upper bound and is normally empty. No turn is
//! refused for want of a range, however long no Server has run. New ranges are
//! cut from it before they are used.
//!
//! A table from before is converted the same way. It becomes the first range,
//! and no row is written again.
use crate::storage_err;
use chrono::{DateTime, Datelike, Days, Months, NaiveTime, Utc};
use munarium_core::Result;
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection, PgConnection, PgPool};

/// A Server that reports this can work with the ranges, and with a check on the
/// table while they are made.
pub const CAPABILITY: &str = "session-ranges";

/// The range without an upper bound.
const LAST: &str = "session_turns_last";
/// The name of a check begins with this, then come its bound and the time at
/// which it was added, each as 12 hexadecimal digits of milliseconds.
const CHECK: &str = "session_ids_";

/// PostgreSQL ended a statement at its time limit.
const OUT_OF_TIME: &str = "57014";

/// The time that one range covers. A change applies to ranges made later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Width {
    Day,
    Week,
    Month,
}

impl std::str::FromStr for Width {
    type Err = &'static str;
    fn from_str(text: &str) -> std::result::Result<Self, Self::Err> {
        match text {
            "day" => Ok(Self::Day),
            "week" => Ok(Self::Week),
            "month" => Ok(Self::Month),
            _ => Err("must be day, week or month"),
        }
    }
}

impl Width {
    /// The first bound after `at`: midnight UTC of a day, a Monday or the first
    /// day of a month.
    fn after(self, at: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let day = at.date_naive();
        let next = match self {
            Self::Day => day.checked_add_days(Days::new(1)),
            Self::Week => day.checked_add_days(Days::new(
                7 - u64::from(day.weekday().num_days_from_monday()),
            )),
            Self::Month => day.with_day(1)?.checked_add_months(Months::new(1)),
        }?;
        Some(next.and_time(NaiveTime::MIN).and_utc())
    }
}

/// What [`prepare`] found or did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ranges {
    /// A range for the time after the present one exists.
    Ready,
    /// Another Server is working on them now.
    Elsewhere,
    /// The database role may not change the table.
    NotAllowed,
    /// An open transaction was in the way. Nothing is lost by trying again soon.
    Postponed,
    /// A Server from before the ranges is running or may be. The table is not
    /// converted until it is gone.
    OlderServer,
    /// A stored session ID is not below the next bound.
    OtherIds,
    /// The database sorts hexadecimal digits in another order than time.
    OtherOrder,
    /// The table has additions that the conversion would not keep.
    Additions(String),
}

/// A bound as it stands in the catalog and as the start of an ID.
pub(crate) fn id_at(at: DateTime<Utc>) -> String {
    format!("ses-{}", digits(at))
}

fn digits(at: DateTime<Utc>) -> String {
    format!("{:012x}", at.timestamp_millis().max(0))
}

fn time_of(digits: &str) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(i64::from_str_radix(digits.get(..12)?, 16).ok()?)
}

/// The constraint that proves the bound of a range before the range is attached.
/// While it is there, the table takes no ID from the bound on.
struct Check {
    name: String,
    bound: DateTime<Utc>,
    since: DateTime<Utc>,
    valid: bool,
}

impl Check {
    fn new(bound: DateTime<Utc>, since: DateTime<Utc>) -> Self {
        Self {
            name: format!("{CHECK}{}_{}", digits(bound), digits(since)),
            bound,
            since,
            valid: false,
        }
    }

    fn named(name: String, valid: bool) -> Option<Self> {
        let (bound, since) = name.strip_prefix(CHECK)?.split_once('_')?;
        let (bound, since) = (time_of(bound)?, time_of(since)?);
        Some(Self {
            name,
            bound,
            since,
            valid,
        })
    }

    /// The part of the time to its bound that has passed.
    fn passed(&self, now: DateTime<Utc>) -> f64 {
        let all = (self.bound - self.since).num_milliseconds().max(1) as f64;
        (now - self.since).num_milliseconds() as f64 / all
    }

    /// Milliseconds until half of that time has passed, as PostgreSQL takes them.
    fn left(&self, now: DateTime<Utc>) -> i32 {
        let half = self.since + (self.bound - self.since) / 2;
        (half - now).num_milliseconds().clamp(1, i32::MAX.into()) as i32
    }
}

/// The table that holds the newest sessions.
struct Newest {
    name: &'static str,
    /// Its lower bound. None for a table that is not converted yet.
    lower: Option<String>,
    check: Option<Check>,
    /// Whether the whole table has statistics. Autovacuum does not make them
    /// for a partitioned table.
    analyzed: bool,
}

impl Newest {
    fn start(&self) -> Option<DateTime<Utc>> {
        time_of(self.lower.as_deref()?.strip_prefix("ses-")?)
    }
}

async fn newest(conn: &mut PgConnection) -> sqlx::Result<Newest> {
    let (partitioned, analyzed): (bool, bool) = sqlx::query_as(
        "SELECT relkind = 'p', reltuples >= 0 FROM pg_class WHERE oid = 'session_turns'::regclass",
    )
    .fetch_one(&mut *conn)
    .await?;
    let name = if partitioned { LAST } else { "session_turns" };
    let lower = if partitioned {
        let bound: String = sqlx::query_scalar(
            "SELECT pg_get_expr(relpartbound, oid) FROM pg_class WHERE oid = $1::text::regclass",
        )
        .bind(name)
        .fetch_one(&mut *conn)
        .await?;
        let lower = bound
            .strip_prefix("FOR VALUES FROM ('")
            .and_then(|rest| rest.strip_suffix("') TO (MAXVALUE)"));
        let Some(lower) = lower else {
            return Err(sqlx::Error::Protocol(format!(
                "{name} has other bounds: {bound}"
            )));
        };
        Some(lower.to_owned())
    } else {
        None
    };
    let check: Option<(String, bool)> = sqlx::query_as(
        "SELECT conname::text, convalidated FROM pg_constraint
          WHERE conrelid = $1::text::regclass AND starts_with(conname::text, $2)
          ORDER BY conname LIMIT 1",
    )
    .bind(name)
    .bind(CHECK)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(Newest {
        name,
        lower,
        check: check.and_then(|(name, valid)| Check::named(name, valid)),
        analyzed,
    })
}

/// Whether the ranges reach a full width beyond `now`.
fn reaches(newest: &Newest, width: Width, now: DateTime<Utc>) -> bool {
    newest.check.is_none()
        && newest
            .start()
            .zip(width.after(now))
            .is_some_and(|(start, next)| start > next)
}

/// Makes sure that `session_turns` has ranges and that the next one is there.
/// Safe at any time and from several Servers. Reads and writes go on meanwhile,
/// except for a moment.
///
/// `direct` is the address of PostgreSQL itself if `pool` goes through a pooler,
/// which could give the lock and the settings of this work to others. Its role
/// can be the owner of the table where the role of `pool` is not.
pub async fn prepare(
    pool: &PgPool,
    direct: Option<&PgConnectOptions>,
    width: Width,
) -> Result<Ranges> {
    let mut pooled = pool.acquire().await.map_err(storage_err)?;
    let now = clock(&mut pooled).await.map_err(storage_err)?;
    let found = newest(&mut pooled).await.map_err(storage_err)?;
    drop(pooled);
    if reaches(&found, width, now) && found.analyzed {
        return Ok(Ranges::Ready);
    }
    on_own_connection(pool, direct, Some(width)).await
}

/// Removes a check that is past half of its time, or else it would at some time
/// refuse new sessions. A Server calls this before it takes requests, because
/// the one that added the check may have stopped long ago.
pub async fn remove_old_check(pool: &PgPool, direct: Option<&PgConnectOptions>) -> Result<Ranges> {
    let mut pooled = pool.acquire().await.map_err(storage_err)?;
    let now = clock(&mut pooled).await.map_err(storage_err)?;
    let found = newest(&mut pooled).await.map_err(storage_err)?;
    drop(pooled);
    if found.check.is_none_or(|check| check.passed(now) < 0.5) {
        return Ok(Ranges::Ready);
    }
    on_own_connection(pool, direct, None).await
}

/// Its lock on the work and its settings end with this connection.
pub(crate) async fn open_own(
    pool: &PgPool,
    direct: Option<&PgConnectOptions>,
) -> Result<PgConnection> {
    let own = pool.connect_options();
    direct.unwrap_or(&own).connect().await.map_err(storage_err)
}

async fn on_own_connection(
    pool: &PgPool,
    direct: Option<&PgConnectOptions>,
    width: Option<Width>,
) -> Result<Ranges> {
    let mut conn = open_own(pool, direct).await?;
    let result = async {
        let now = clock(&mut conn).await?;
        match width {
            Some(width) => prepare_on(&mut conn, width, now).await,
            // Without the lock on the work: a Server that is validating now
            // holds the table as well, and this one waits behind it.
            None => match newest(&mut conn).await? {
                Newest {
                    name,
                    check: Some(check),
                    ..
                } if check.passed(now) >= 0.5 => remove(&mut conn, name, &check, now)
                    .await
                    .map(|()| Ranges::Ready),
                _ => Ok(Ranges::Ready),
            },
        }
    }
    .await;
    conn.close().await.map_err(storage_err)?;
    outcome(result)
}

pub(crate) fn outcome(result: sqlx::Result<Ranges>) -> Result<Ranges> {
    match result {
        Ok(ranges) => Ok(ranges),
        Err(error) => match error.as_database_error().and_then(|e| e.code()).as_deref() {
            Some("42501") => Ok(Ranges::NotAllowed),
            // A lock that was not free in time, or a deadlock that ended this.
            Some("55P03" | "40P01" | OUT_OF_TIME) => Ok(Ranges::Postponed),
            Some("23514") => Ok(Ranges::OtherIds),
            _ => Err(storage_err(error)),
        },
    }
}

async fn clock(conn: &mut PgConnection) -> sqlx::Result<DateTime<Utc>> {
    sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(conn)
        .await
}

pub(crate) async fn limit_lock(conn: &mut PgConnection, limit: &str) -> sqlx::Result<()> {
    sqlx::query(
        "SELECT set_config('statement_timeout', '0', false), set_config('lock_timeout', $1, false)",
    )
    .bind(limit)
    .execute(conn)
    .await?;
    Ok(())
}

/// 0 is no limit.
async fn limit_statement(conn: &mut PgConnection, millis: i32) -> sqlx::Result<()> {
    sqlx::query("SELECT set_config('statement_timeout', $1, false)")
        .bind(millis.to_string())
        .execute(conn)
        .await?;
    Ok(())
}

/// The work on the ranges.
pub(crate) const WORK: &str = "munarium:session-ranges";

/// Whether this connection has a work that one Server does at a time.
pub(crate) async fn take_work(conn: &mut PgConnection, work: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
        .bind(work)
        .fetch_one(conn)
        .await
}

async fn prepare_on(
    conn: &mut PgConnection,
    width: Width,
    now: DateTime<Utc>,
) -> sqlx::Result<Ranges> {
    if !take_work(conn, WORK).await? {
        return Ok(Ranges::Elsewhere);
    }
    limit_lock(conn, "250ms").await?;
    let mut made = false;
    let (start, begin) = (now, std::time::Instant::now());
    // Each pass makes one range. More than one is only missing after a stop or a
    // change of the width.
    loop {
        let now = start + begin.elapsed();
        let found = newest(conn).await?;
        if reaches(&found, width, now) {
            if made || !found.analyzed {
                // This does not wait in front of writers, so it may wait long.
                limit_lock(conn, "0").await?;
                run(conn, "ANALYZE session_turns".to_owned()).await?;
            }
            return Ok(Ranges::Ready);
        }
        if let Some(check) = &found.check {
            if check.passed(now) >= 0.5 {
                remove(conn, found.name, check, now).await?;
                continue;
            }
        }
        if found.lower.is_none() {
            if let Some(reason) = obstacle(conn).await? {
                if let Some(check) = &found.check {
                    remove(conn, found.name, check, now).await?;
                }
                return Ok(reason);
            }
        }
        let empty = is_empty(conn, found.name).await?;
        let bound = match (&found.check, found.start()) {
            (Some(check), _) => Some(check.bound),
            (None, Some(start)) if start > now => width.after(start),
            // Ranges for a time that has passed are not made one by one.
            (None, _) => width.after(now).and_then(|next| width.after(next)),
        };
        let Some(bound) = bound else {
            return Err(sqlx::Error::Protocol("no time for the next bound".into()));
        };
        let check = if empty && found.check.is_none() {
            None
        } else if found.check.is_none() && reaches_beyond(conn, found.name, bound).await? {
            return Ok(Ranges::OtherIds);
        } else {
            Some(validate(conn, &found, bound, now).await?)
        };
        // If a session came first, the next pass proves the bound.
        made |= cut(conn, &found, bound, check.as_deref()).await?;
    }
}

async fn is_empty(conn: &mut PgConnection, table: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(&format!("SELECT NOT EXISTS (SELECT FROM {table})"))
        .fetch_one(conn)
        .await
}

/// Whether an ID is stored that Server cannot have made before `bound`. Without
/// this, the check would refuse such IDs until it has found one.
async fn reaches_beyond(
    conn: &mut PgConnection,
    table: &str,
    bound: DateTime<Utc>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT FROM {table} WHERE session_id >= $1)"
    ))
    .bind(id_at(bound))
    .fetch_one(conn)
    .await
}

/// Proves with a check that all rows are below `bound` and returns its name.
/// Writes go on.
async fn validate(
    conn: &mut PgConnection,
    found: &Newest,
    bound: DateTime<Utc>,
    now: DateTime<Utc>,
) -> sqlx::Result<String> {
    let added = Check::new(bound, now);
    let check = found.check.as_ref().unwrap_or(&added);
    if check.valid {
        return Ok(check.name.clone());
    }
    let name = found.name;
    if found.check.is_none() {
        let from = match &found.lower {
            Some(lower) => format!("session_id >= '{lower}' AND "),
            None => String::new(),
        };
        sqlx::query(&format!(
            "ALTER TABLE {name} ADD CONSTRAINT {} CHECK ({from}session_id < '{}') NOT VALID",
            check.name,
            id_at(bound)
        ))
        .execute(&mut *conn)
        .await?;
    }
    // It reads the whole table. It ends at half of the time to the bound, long
    // before the check would refuse a session.
    limit_statement(conn, check.left(now)).await?;
    let validated = sqlx::query(&format!(
        "ALTER TABLE {name} VALIDATE CONSTRAINT {}",
        check.name
    ))
    .execute(&mut *conn)
    .await;
    limit_statement(conn, 0).await?;
    if let Err(error) = validated {
        match error.as_database_error().and_then(|e| e.code()).as_deref() {
            // Another ID was stored since. The table must not go on refusing such IDs.
            Some("23514") => {
                limit_lock(conn, "0").await?;
                drop_check(conn, name, &check.name).await?;
            }
            Some(OUT_OF_TIME) => remove(conn, name, check, now).await?,
            _ => {}
        }
        return Err(error);
    }
    Ok(check.name.clone())
}

/// Removes a check in time. At first it gives up soon if the lock is not free.
/// Near the bound it waits, and writers wait behind it. That is better than to
/// refuse their sessions.
async fn remove(
    conn: &mut PgConnection,
    table: &str,
    check: &Check,
    now: DateTime<Utc>,
) -> sqlx::Result<()> {
    limit_lock(
        conn,
        if check.passed(now) < 0.9 {
            "250ms"
        } else {
            "0"
        },
    )
    .await?;
    drop_check(conn, table, &check.name).await?;
    limit_lock(conn, "250ms").await
}

async fn drop_check(conn: &mut PgConnection, table: &str, check: &str) -> sqlx::Result<()> {
    run(
        conn,
        format!("ALTER TABLE {table} DROP CONSTRAINT IF EXISTS {check}"),
    )
    .await
}

/// Makes the newest table the range below `bound` and puts an empty one after
/// it. `check` has proved the bound, so this takes a moment only. Without a
/// check the table must be empty. False if something changed meanwhile, which
/// the next pass then finds.
async fn cut(
    conn: &mut PgConnection,
    found: &Newest,
    bound: DateTime<Utc>,
    check: Option<&str>,
) -> sqlx::Result<bool> {
    let bound = id_at(bound);
    let mut tx = conn.begin().await?;
    let (closed, from) = match &found.lower {
        Some(lower) => {
            run(
                &mut tx,
                format!("ALTER TABLE session_turns DETACH PARTITION {LAST}"),
            )
            .await?;
            (
                format!("session_turns_{}", lower.trim_start_matches("ses-")),
                format!("'{lower}'"),
            )
        }
        None => {
            let lock = "LOCK TABLE session_turns IN ACCESS EXCLUSIVE MODE";
            run(&mut tx, lock.to_owned()).await?;
            // Something may have been added during the validation.
            if additions(&mut tx, "session_turns", &ours())
                .await?
                .is_some()
            {
                tx.rollback().await?;
                return Ok(false);
            }
            ("session_turns_first".to_owned(), "MINVALUE".to_owned())
        }
    };
    if check.is_none() && !is_empty(&mut tx, found.name).await? {
        tx.rollback().await?;
        return Ok(false);
    }
    run(
        &mut tx,
        format!("ALTER TABLE {} RENAME TO {closed}", found.name),
    )
    .await?;
    if found.lower.is_none() {
        make_parent(&mut tx, &closed).await?;
    }
    let owner = owner(&mut tx, "session_turns").await?;
    for statement in [
        format!(
            "ALTER TABLE session_turns ATTACH PARTITION {closed}
             FOR VALUES FROM ({from}) TO ('{bound}')"
        ),
        format!("CREATE TABLE {LAST} (LIKE session_turns INCLUDING DEFAULTS INCLUDING STORAGE)"),
        format!("ALTER TABLE {LAST} OWNER TO {owner}"),
        format!(
            "ALTER TABLE session_turns ATTACH PARTITION {LAST}
             FOR VALUES FROM ('{bound}') TO (MAXVALUE)"
        ),
    ] {
        run(&mut tx, statement).await?;
    }
    // The check was the proof. Now the range has the same rule.
    if let Some(check) = check {
        drop_check(&mut tx, &closed, check).await?;
    }
    tx.commit().await?;
    Ok(true)
}

async fn owner(conn: &mut PgConnection, table: &str) -> sqlx::Result<String> {
    sqlx::query_scalar(
        "SELECT quote_ident(pg_get_userbyid(relowner)) FROM pg_class WHERE oid = $1::text::regclass",
    )
    .bind(table)
    .fetch_one(conn)
    .await
}

pub(crate) async fn run(conn: &mut PgConnection, statement: String) -> sqlx::Result<()> {
    sqlx::query(&statement).execute(conn).await?;
    Ok(())
}

/// The partitioned table with the columns, key, owner, rights and trigger of
/// the table that becomes its first range.
async fn make_parent(conn: &mut PgConnection, first: &str) -> sqlx::Result<()> {
    for statement in [
        format!("DROP TRIGGER certified_turn_changed ON {first}"),
        // The name is for the key of the whole table.
        format!("ALTER INDEX IF EXISTS session_turns_pkey RENAME TO {first}_pkey"),
        format!(
            "CREATE TABLE session_turns
             (LIKE {first} INCLUDING DEFAULTS INCLUDING STORAGE INCLUDING INDEXES)
             PARTITION BY RANGE (session_id)"
        ),
        "CREATE TRIGGER certified_turn_changed
         AFTER DELETE OR UPDATE OF query,hits,envelope,completion,hierarchy ON session_turns
         FOR EACH ROW EXECUTE FUNCTION retire_certified_turn()"
            .to_owned(),
    ] {
        run(conn, statement).await?;
    }
    copy_rights(conn, first, "session_turns").await
}

/// Gives a table the owner and the rights of another one.
pub(crate) async fn copy_rights(conn: &mut PgConnection, from: &str, to: &str) -> sqlx::Result<()> {
    let rights: Vec<String> = sqlx::query_scalar(
        "SELECT format('GRANT %s ON %s TO %s%s', r.privilege_type, $2::text,
                       CASE WHEN r.grantee = 0 THEN 'PUBLIC'
                            ELSE quote_ident(pg_get_userbyid(r.grantee)) END,
                       CASE WHEN r.is_grantable THEN ' WITH GRANT OPTION' ELSE '' END)
           FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) r
          WHERE c.oid = $1::text::regclass AND r.grantee <> c.relowner",
    )
    .bind(from)
    .bind(to)
    .fetch_all(&mut *conn)
    .await?;
    for statement in rights {
        run(conn, statement).await?;
    }
    let owner = owner(conn, from).await?;
    run(conn, format!("ALTER TABLE {to} OWNER TO {owner}")).await
}

/// Why the table must not be converted now.
async fn obstacle(conn: &mut PgConnection) -> sqlx::Result<Option<Ranges>> {
    // If every Server of this version stopped in the middle of the conversion,
    // an older one would not remove the check in time.
    if older_server(conn, CAPABILITY).await? {
        return Ok(Some(Ranges::OlderServer));
    }
    if !time_order(conn).await? {
        return Ok(Some(Ranges::OtherOrder));
    }
    Ok(additions(conn, "session_turns", &ours())
        .await?
        .map(Ranges::Additions))
}

/// Whether a Server without this capability is running, or was not long ago.
pub(crate) async fn older_server(conn: &mut PgConnection, capability: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM server_replica_heartbeats
          WHERE NOT capabilities @> ARRAY[$1::text]
            AND expires_at > now() - make_interval(secs => $2::double precision))",
    )
    .bind(capability)
    .bind(crate::fleet::UNCONFIRMED_SECS as f64)
    .fetch_one(conn)
    .await
}

/// The name, the lower and the upper bound of each range that has an upper one.
/// The first range has an empty lower bound.
pub(crate) async fn closed_ranges(
    conn: &mut PgConnection,
) -> sqlx::Result<Vec<(String, String, String)>> {
    let found: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.relname::text, pg_get_expr(c.relpartbound, c.oid)
           FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
          WHERE i.inhparent = 'session_turns'::regclass AND c.relname <> $1",
    )
    .bind(LAST)
    .fetch_all(conn)
    .await?;
    found
        .into_iter()
        .map(|(name, bound)| {
            bound
                .strip_prefix("FOR VALUES FROM (")
                .and_then(|rest| rest.strip_suffix("')"))
                .and_then(|rest| rest.split_once(") TO ('"))
                .map(|(from, to)| {
                    let from = if from == "MINVALUE" {
                        ""
                    } else {
                        from.trim_matches('\'')
                    };
                    (name.clone(), from.to_owned(), to.to_owned())
                })
                .ok_or_else(|| sqlx::Error::Protocol(format!("{name} has other bounds: {bound}")))
        })
        .collect()
}

/// Whether the order of the column is the order of time. The IDs have the same
/// length and differ in hexadecimal digits only. Most languages sort these like
/// their bytes. Some have letters of their own: Danish sorts `aa` after `z`. An
/// order can also read digits as numbers or put letters before them. Each of
/// these rules shows in a group of three digits.
async fn time_order(conn: &mut PgConnection) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "WITH ids(id) AS (
             SELECT session_id FROM session_turns WHERE false
             UNION ALL
             SELECT 'ses-' || lpad(to_hex(n), 3, '0') FROM generate_series(0, 4095) AS n
         )
         SELECT bool_and(here = bytes) FROM (
             SELECT row_number() OVER (ORDER BY id) AS here,
                    row_number() OVER (ORDER BY id COLLATE \"C\") AS bytes
               FROM ids) AS places",
    )
    .fetch_one(conn)
    .await
}

/// What Server itself has on a table: names, and for constraints how they begin.
pub(crate) struct Ours {
    pub(crate) triggers: Vec<&'static str>,
    pub(crate) constraints: Vec<&'static str>,
    pub(crate) indexes: Vec<&'static str>,
}

fn ours() -> Ours {
    Ours {
        triggers: vec!["certified_turn_changed"],
        constraints: vec![CHECK],
        indexes: Vec::new(),
    }
}

/// Anything on a table that Server did not make and that would stay behind on
/// its first range or part.
pub(crate) async fn additions(
    conn: &mut PgConnection,
    table: &str,
    ours: &Ours,
) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar(
        "WITH t AS (SELECT oid, relrowsecurity FROM pg_class WHERE oid = $1::text::regclass)
         SELECT string_agg(name, ', ' ORDER BY name) FROM (
             SELECT 'trigger ' || tgname FROM pg_trigger, t
              WHERE tgrelid = t.oid AND NOT tgisinternal AND tgname <> ALL($2)
             UNION ALL
             SELECT 'constraint ' || conname FROM pg_constraint, t
              WHERE (conrelid = t.oid OR confrelid = t.oid) AND contype NOT IN ('p', 'n')
                AND NOT EXISTS (SELECT FROM unnest($3) AS o(name) WHERE starts_with(conname::text, o.name))
             UNION ALL
             SELECT DISTINCT 'view ' || r.ev_class::regclass FROM pg_depend d
               JOIN pg_rewrite r ON r.oid = d.objid, t
              WHERE d.classid = 'pg_rewrite'::regclass AND d.refobjid = t.oid
             UNION ALL
             SELECT 'publication ' || p.pubname FROM pg_publication_rel r
               JOIN pg_publication p ON p.oid = r.prpubid, t WHERE r.prrelid = t.oid
             UNION ALL
             SELECT 'rights on column ' || attname FROM pg_attribute, t
              WHERE attrelid = t.oid AND attacl IS NOT NULL
             UNION ALL
             SELECT 'row security' FROM t WHERE relrowsecurity
             UNION ALL
             SELECT 'policy ' || polname FROM pg_policy, t WHERE polrelid = t.oid
             UNION ALL
             SELECT 'index ' || relname FROM pg_index JOIN pg_class i ON i.oid = indexrelid, t
              WHERE indrelid = t.oid AND NOT indisprimary AND relname <> ALL($4)
             UNION ALL
             SELECT 'statistics ' || stxname FROM pg_statistic_ext, t WHERE stxrelid = t.oid
         ) a(name)",
    )
    .bind(table)
    .bind(&ours.triggers)
    .bind(&ours.constraints)
    .bind(&ours.indexes)
    .fetch_one(conn)
    .await
}

#[cfg(test)]
#[path = "session_ranges_tests.rs"]
pub(crate) mod tests;
