//! Integration tests for `DynamoBotRepository` against a real DynamoDB Local
//! instance.
//!
//! The fixture lives in `common::dynamo`, which prefers the Dev Container's
//! compose service and falls back to `testcontainers`. Each test gets a table of
//! its own; a suite that finds neither server prints a skip message and returns
//! successfully so `cargo test` stays green without Docker.

mod common;

use pbtb_rust::domain::bot::{Bot, BotRepository};
use pbtb_rust::domain::configswitch::{
    ConfigSwitchEvent, ConfigSwitchKind, ConfigSwitchRepository,
};
use pbtb_rust::domain::engine::Runtime;
use pbtb_rust::domain::exchange::Exchange;
use pbtb_rust::domain::runtime::{
    BotRuntime, BotRuntimeRepository, ClaimNote, RuntimePhase, StartClaim, StartLockRepository,
};
use pbtb_rust::infra::botrepository::DynamoBotRepository;

#[tokio::test]
async fn dynamo_bot_repository_roundtrip() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };

    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());

    // --- save then find returns the bot with matching fields ---
    let bot = Bot::create(
        "user-1".to_string(),
        Exchange::Bybit,
        "alpha-bot".to_string(),
        "ak-123".to_string(),
        "sk-456".to_string(),
        1_700_000_000,
    );
    repo.save(&bot).await.expect("save should succeed");

    let found = BotRepository::find(&repo, "user-1", "alpha-bot")
        .await
        .expect("find should not error")
        .expect("bot should be found");
    assert_eq!(found.id, "alpha-bot");
    assert_eq!(found.user_id, "user-1");
    assert_eq!(found.name, "alpha-bot");
    assert_eq!(found.api_key, "ak-123");
    assert_eq!(found.secret_key, "sk-456");
    assert!(!found.enabled, "Bot::create starts disabled");
    assert_eq!(found.runtime, Runtime::Py, "Bot::create defaults to py");
    assert_eq!(found.created_at, 1_700_000_000);

    // --- find for non-existent id returns None ---
    let missing = BotRepository::find(&repo, "user-1", "does-not-exist")
        .await
        .expect("find should not error");
    assert!(missing.is_none());

    // --- mutate (enable) then save then find reflects the update ---
    let mut updated = found.clone();
    updated.enable(1_700_000_100);
    updated.set_runtime(Runtime::Rs, 1_700_000_100).unwrap();
    repo.save(&updated)
        .await
        .expect("update save should succeed");

    let refound = BotRepository::find(&repo, "user-1", "alpha-bot")
        .await
        .expect("find should not error")
        .expect("updated bot should be found");
    assert!(refound.enabled, "enable() should persist");
    assert_eq!(refound.runtime, Runtime::Rs, "set_runtime() should persist");
    assert_eq!(refound.updated_at, 1_700_000_100);

    // --- find_by_user_id returns all bots and excludes runtime rows ---
    let bot2 = Bot::create(
        "user-1".to_string(),
        Exchange::Bybit,
        "beta-bot".to_string(),
        "ak-2".to_string(),
        "sk-2".to_string(),
        1_700_000_000,
    );
    repo.save(&bot2).await.expect("save bot2 should succeed");

    // Record a runtime row for alpha-bot (sk = ecs_task_metadata#alpha-bot).
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(
            "user-1".to_string(),
            "alpha-bot".to_string(),
            "task-abc".to_string(),
            1,
            1_700_000_200,
        ),
    )
    .await
    .expect("record runtime should succeed");

    let all = repo
        .find_by_user_id("user-1")
        .await
        .expect("find_by_user_id should not error");
    assert_eq!(
        all.len(),
        2,
        "should return both bots and NOT the ecs_task_metadata# runtime row"
    );
    let mut ids: Vec<String> = all.iter().map(|b| b.id.clone()).collect();
    ids.sort();
    assert_eq!(ids, vec!["alpha-bot".to_string(), "beta-bot".to_string()]);

    // --- BotRuntime: record(running) then find returns Running w/ task_id+version ---
    let rt = BotRuntimeRepository::find(&repo, "user-1", "alpha-bot")
        .await
        .expect("runtime find should not error")
        .expect("runtime should exist");
    assert_eq!(rt.phase, RuntimePhase::Running);
    assert_eq!(rt.task_id.as_deref(), Some("task-abc"));
    assert_eq!(rt.version, 1);

    // --- settle_stopped(task) then find returns Stopped with task_id None ---
    BotRuntimeRepository::settle_stopped(
        &repo,
        "user-1",
        "alpha-bot",
        "task-abc",
        1,
        1_700_000_300,
    )
    .await
    .expect("settle stopped should succeed");

    let rt_stopped = BotRuntimeRepository::find(&repo, "user-1", "alpha-bot")
        .await
        .expect("runtime find should not error")
        .expect("runtime should exist");
    assert_eq!(rt_stopped.phase, RuntimePhase::Stopped);
    assert_eq!(rt_stopped.task_id, None);

    // --- delete removes the bot ---
    repo.delete("user-1", "alpha-bot")
        .await
        .expect("delete should succeed");
    let after_delete = BotRepository::find(&repo, "user-1", "alpha-bot")
        .await
        .expect("find should not error");
    assert!(after_delete.is_none(), "bot should be gone after delete");
}

/// The money-critical exclusive-start lock: exercises the atomic CAS, the
/// starting->running transition via the observed-write path, AlreadyRunning /
/// AlreadyStarting reporting, release, and stale-lock recovery against real
/// DynamoDB Local. Skips gracefully without Docker.
#[tokio::test]
async fn public_url_round_trips() {
    let Some(db) = common::dynamo::start().await else {
        return;
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let link = "https://www.bybit.com/copyTrade/trade-center/detail?leaderMark=abc";

    let mut bot = Bot::create(
        "user-1".to_string(),
        Exchange::Bybit,
        "shown-bot".to_string(),
        "ak".to_string(),
        "sk".to_string(),
        1_700_000_000,
    );
    repo.save(&bot).await.expect("save");
    let found = BotRepository::find(&repo, "user-1", "shown-bot")
        .await
        .expect("find")
        .expect("saved");
    assert_eq!(found.public_url, None, "a fresh bot is private");

    bot.set_public_url(Some(link.to_string()), 1_700_000_100)
        .expect("a bybit link");
    repo.save(&bot).await.expect("save with link");
    let found = BotRepository::find(&repo, "user-1", "shown-bot")
        .await
        .expect("find")
        .expect("saved");
    assert_eq!(found.public_url.as_deref(), Some(link));
    assert_eq!(found.updated_at, 1_700_000_100);

    bot.set_public_url(None, 1_700_000_200).expect("off");
    repo.save(&bot).await.expect("save without link");
    let found = BotRepository::find(&repo, "user-1", "shown-bot")
        .await
        .expect("find")
        .expect("saved");
    assert_eq!(found.public_url, None, "off removes the attribute");
    assert_eq!(found.updated_at, 1_700_000_200);
}

#[tokio::test]
async fn the_showcase_choice_round_trips_beside_the_link() {
    let Some(db) = common::dynamo::start().await else {
        return;
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let link = "https://www.bybit.com/copyTrade/trade-center/detail?leaderMark=abc";

    let mut bot = Bot::create(
        "user-1".to_string(),
        Exchange::Bybit,
        "hidden-bot".to_string(),
        "ak".to_string(),
        "sk".to_string(),
        1_700_000_000,
    );
    bot.set_public_url(Some(link.to_string()), 1_700_000_000)
        .expect("a bybit link");
    repo.save(&bot).await.expect("save");
    let found = BotRepository::find(&repo, "user-1", "hidden-bot")
        .await
        .expect("find")
        .expect("saved");
    assert_eq!(found.showcase, None, "no choice made yet");
    assert!(found.on_showcase());

    bot.set_showcase(false, 1_700_000_100);
    repo.save(&bot).await.expect("save hidden");
    let found = BotRepository::find(&repo, "user-1", "hidden-bot")
        .await
        .expect("find")
        .expect("saved");
    assert_eq!(found.showcase, Some(false));
    assert!(!found.on_showcase());
    assert_eq!(
        found.public_url.as_deref(),
        Some(link),
        "hiding keeps the link"
    );
}

#[tokio::test]
async fn start_lock_cas_and_lifecycle() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let (u, b) = ("user-1", "lock-bot");

    // Absent row -> claim succeeds; row is `starting` with no task id yet.
    assert_eq!(
        repo.try_acquire_start(u, b, 1000, 600).await.unwrap(),
        StartClaim::Acquired
    );
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Starting);
    assert_eq!(rt.task_id, None);

    // A fresh `starting` lock blocks a second claim — never two launches.
    assert_eq!(
        repo.try_acquire_start(u, b, 1001, 600).await.unwrap(),
        StartClaim::AlreadyStarting
    );

    // Attaching the task id keeps the lock `starting` and the claim timestamp.
    repo.attach_started_task(u, b, "task-1").await.unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Starting);
    assert_eq!(rt.task_id.as_deref(), Some("task-1"));

    // The Lambda's RUNNING write (later observed_at) transitions starting->running.
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-1".into(), 1, 1010),
    )
    .await
    .unwrap();
    assert_eq!(
        BotRuntimeRepository::find(&repo, u, b)
            .await
            .unwrap()
            .unwrap()
            .phase,
        RuntimePhase::Running
    );

    // While running, a claim reports AlreadyRunning (no relaunch).
    assert_eq!(
        repo.try_acquire_start(u, b, 1020, 600).await.unwrap(),
        StartClaim::AlreadyRunning
    );

    // After a stop, a new claim succeeds.
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-1", 1, 1030)
        .await
        .unwrap();
    assert_eq!(
        repo.try_acquire_start(u, b, 1040, 600).await.unwrap(),
        StartClaim::Acquired
    );

    // release_start rolls a held lock back to stopped.
    repo.release_start(u, b, 1050).await.unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Stopped);
    assert_eq!(rt.task_id, None);

    // Stale-lock recovery: a held lock is not stealable while fresh, but is
    // reclaimable once older than stale_after.
    assert_eq!(
        repo.try_acquire_start(u, b, 2000, 600).await.unwrap(),
        StartClaim::Acquired
    );
    assert_eq!(
        repo.try_acquire_start(u, b, 2100, 600).await.unwrap(),
        StartClaim::AlreadyStarting
    );
    assert_eq!(
        repo.try_acquire_start(u, b, 2700, 600).await.unwrap(),
        StartClaim::Acquired
    );
}

/// A launcher whose clock runs ahead stamps its claim after the ECS event time
/// of the task it launched; that RUNNING still settles the claim to running,
/// before or after the id is attached, while a RUNNING of another task does not.
#[tokio::test]
async fn running_settles_a_claim_stamped_ahead_of_the_event() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let u = "user-1";

    // Attached claim: the RUNNING of the claimed task lands; another task's does not.
    let b = "skew-attached";
    assert_eq!(
        repo.try_acquire_start(u, b, 2010, 600).await.unwrap(),
        StartClaim::Acquired
    );
    repo.attach_started_task(u, b, "task-new").await.unwrap();
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-old".into(), 1, 2001),
    )
    .await
    .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Starting);
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-new".into(), 1, 2001),
    )
    .await
    .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Running);
    assert_eq!(rt.task_id.as_deref(), Some("task-new"));

    let phase_and_task = |rt: BotRuntime| (rt.phase, rt.task_id);

    // RUNNING before attach: kept on the claim, settled by the attach of that id.
    // A late RUNNING of another task beside it does not displace it.
    let b = "pending-then-attach";
    repo.try_acquire_start(u, b, 10_000, 600).await.unwrap();
    repo.note_running_on_claim(u, b, "task-old").await.unwrap();
    repo.note_running_on_claim(u, b, "task-new").await.unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(phase_and_task(rt), (RuntimePhase::Starting, None));
    repo.attach_started_task(u, b, "task-new").await.unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.version, 1, "a first launch settles at generation one");
    assert_eq!(
        phase_and_task(rt),
        (RuntimePhase::Running, Some("task-new".to_string()))
    );

    // Only another task's RUNNING was kept: the attach leaves the claim starting.
    let b = "pending-other";
    repo.try_acquire_start(u, b, 10_000, 600).await.unwrap();
    repo.note_running_on_claim(u, b, "task-old").await.unwrap();
    repo.attach_started_task(u, b, "task-new").await.unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        phase_and_task(rt),
        (RuntimePhase::Starting, Some("task-new".to_string()))
    );
    // A new claim drops what the old one kept.
    repo.release_start(u, b, 10_010).await.unwrap();
    repo.try_acquire_start(u, b, 10_020, 600).await.unwrap();
    repo.attach_started_task(u, b, "task-old").await.unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Starting);

    // Attach first: a kept RUNNING of the attached id settles the row, another's does not.
    let b = "attach-then-note";
    repo.try_acquire_start(u, b, 10_000, 600).await.unwrap();
    repo.attach_started_task(u, b, "task-new").await.unwrap();
    repo.note_running_on_claim(u, b, "task-old").await.unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Starting);
    repo.note_running_on_claim(u, b, "task-new").await.unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        phase_and_task(rt),
        (RuntimePhase::Running, Some("task-new".to_string()))
    );
}

/// A launcher whose clock runs behind stamps its claim before the ECS event
/// time of a late RUNNING of another task (the one the claim replaced): that
/// RUNNING must not take the claim, attached or not.
#[tokio::test]
async fn running_of_another_task_newer_than_a_claim_leaves_it_starting() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let u = "user-1";

    let b = "behind-attached";
    repo.try_acquire_start(u, b, 2000, 600).await.unwrap();
    repo.attach_started_task(u, b, "task-new").await.unwrap();
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-old".into(), 1, 2010),
    )
    .await
    .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (rt.phase, rt.task_id),
        (RuntimePhase::Starting, Some("task-new".to_string()))
    );

    let b = "behind-unattached";
    repo.try_acquire_start(u, b, 2000, 600).await.unwrap();
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-old".into(), 1, 2010),
    )
    .await
    .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((rt.phase, rt.task_id), (RuntimePhase::Starting, None));

    // The attached task's own RUNNING, newer than the claim, lands; a STOPPED
    // of it kept before the attach refuses it.
    let b = "behind-own";
    repo.try_acquire_start(u, b, 2000, 600).await.unwrap();
    repo.attach_started_task(u, b, "task-new").await.unwrap();
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-new".into(), 1, 2010),
    )
    .await
    .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Running);

    let b = "behind-own-stopped";
    repo.try_acquire_start(u, b, 2000, 600).await.unwrap();
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-new", 1, 2005)
        .await
        .unwrap();
    repo.attach_started_task(u, b, "task-new").await.unwrap();
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-new".into(), 1, 2010),
    )
    .await
    .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Starting);
}

/// A stale claim the launcher never attached to reads back the RUNNINGs kept
/// on it, and adopting one of them settles the claim it was read as, only.
#[tokio::test]
async fn a_stale_claim_adopts_a_kept_task() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let (u, b) = ("user-1", "adopt");

    repo.try_acquire_start(u, b, 2000, 600).await.unwrap();
    repo.note_running_on_claim(u, b, "task-live").await.unwrap();
    let rt = BotRuntimeRepository::find_consistent(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.pending_task_ids, vec!["task-live".to_string()]);

    // Not a kept task, or not the claim read: nothing settles.
    assert!(
        !repo
            .adopt_pending_task(u, b, "task-other", 2000)
            .await
            .unwrap()
    );
    assert!(
        !repo
            .adopt_pending_task(u, b, "task-live", 1999)
            .await
            .unwrap()
    );
    assert!(
        repo.adopt_pending_task(u, b, "task-live", 2000)
            .await
            .unwrap()
    );
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (rt.phase, rt.task_id.as_deref()),
        (RuntimePhase::Running, Some("task-live"))
    );
    assert!(rt.pending_task_ids.is_empty());
    assert_eq!(rt.version, 1);

    // A kept task whose STOPPED also reached the claim is not adopted.
    let b = "adopt-stopped";
    repo.try_acquire_start(u, b, 2000, 600).await.unwrap();
    repo.note_running_on_claim(u, b, "task-x").await.unwrap();
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-x", 1, 2001)
        .await
        .unwrap();
    assert!(!repo.adopt_pending_task(u, b, "task-x", 2000).await.unwrap());
}

/// A launch whose task stops before the launcher attaches its id: the id-less
/// claim refuses the STOPPED, and whatever order the RUNNING, the STOPPED and
/// the attach arrive in, the row is left `starting(X)` for the liveness-gated
/// reclaim, never `running(X)` for a task that is gone.
#[tokio::test]
async fn a_stop_before_the_attach_keeps_the_claim_from_running() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let u = "user-1";
    let starting_x = (RuntimePhase::Starting, Some("task-x".to_string()));

    // RUNNING, STOPPED, attach.
    let b = "run-stop-attach";
    repo.try_acquire_start(u, b, 10_000, 600).await.unwrap();
    repo.note_running_on_claim(u, b, "task-x").await.unwrap();
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-x", 1, 9_990)
        .await
        .unwrap();
    repo.attach_started_task(u, b, "task-x").await.unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((rt.phase, rt.task_id), starting_x);

    // STOPPED, RUNNING, attach.
    let b = "stop-run-attach";
    repo.try_acquire_start(u, b, 10_000, 600).await.unwrap();
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-x", 1, 9_990)
        .await
        .unwrap();
    repo.note_running_on_claim(u, b, "task-x").await.unwrap();
    repo.attach_started_task(u, b, "task-x").await.unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((rt.phase, rt.task_id), starting_x);

    // STOPPED, attach, then a late RUNNING by either path.
    let b = "stop-attach-run";
    repo.try_acquire_start(u, b, 10_000, 600).await.unwrap();
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-x", 1, 9_990)
        .await
        .unwrap();
    repo.attach_started_task(u, b, "task-x").await.unwrap();
    assert_eq!(
        repo.note_running_on_claim(u, b, "task-x").await.unwrap(),
        ClaimNote::Untouched
    );
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-x".into(), 1, 9_980),
    )
    .await
    .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((rt.phase, rt.task_id), starting_x);

    // The note reports what it did.
    let b = "note-outcomes";
    repo.try_acquire_start(u, b, 10_000, 600).await.unwrap();
    assert_eq!(
        repo.note_running_on_claim(u, b, "task-y").await.unwrap(),
        ClaimNote::Kept
    );
    repo.attach_started_task(u, b, "task-x").await.unwrap();
    assert_eq!(
        repo.note_running_on_claim(u, b, "task-x").await.unwrap(),
        ClaimNote::Settled
    );
}

/// The restart lock keyed on the stopped task id: a stopped task can be replaced
/// at most once, so a duplicate or late STOPPED event never double-launches.
#[tokio::test]
async fn start_lock_restart_is_idempotent_per_stopped_task() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let (u, b) = ("user-1", "restart-bot");

    // A task is observed running at version 5.
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-1".into(), 5, 1000),
    )
    .await
    .unwrap();

    // First STOPPED(task-1): claim succeeds, row -> starting, version bumped, id cleared.
    assert_eq!(
        repo.try_acquire_restart(u, b, "task-1", 1100)
            .await
            .unwrap(),
        StartClaim::Acquired
    );
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Starting);
    assert_eq!(
        rt.task_id, None,
        "task id cleared while the replacement launches"
    );
    assert_eq!(rt.version, 6, "restart counter bumped");

    // Duplicate STOPPED(task-1): the id is already cleared, so the claim is refused.
    // The restart path only distinguishes Acquired from "nothing to restart".
    assert_ne!(
        repo.try_acquire_restart(u, b, "task-1", 1101)
            .await
            .unwrap(),
        StartClaim::Acquired
    );

    // The replacement is launched and attached, then comes up as task-2.
    repo.attach_started_task(u, b, "task-2").await.unwrap();
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-2".into(), 6, 1200),
    )
    .await
    .unwrap();

    // A late STOPPED(task-1) after task-2 is running is rejected — task-1 is no longer current.
    assert_ne!(
        repo.try_acquire_restart(u, b, "task-1", 1300)
            .await
            .unwrap(),
        StartClaim::Acquired
    );
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        rt.phase,
        RuntimePhase::Running,
        "the live task-2 is untouched by the stale event"
    );
    assert_eq!(rt.task_id.as_deref(), Some("task-2"));

    // STOPPED(task-2) (the current task) is honoured.
    assert_eq!(
        repo.try_acquire_restart(u, b, "task-2", 1400)
            .await
            .unwrap(),
        StartClaim::Acquired
    );
}

/// A restart's own StopTask stamps `stopping` on the task it stopped; the
/// STOPPED event that follows must still be able to claim the relaunch, or the
/// row would sit `stopping` for the stale window with nothing coming back.
#[tokio::test]
async fn restart_claim_admits_the_stopping_row_of_the_task_it_stopped() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let (u, b) = ("user-1", "restarting-bot");

    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-1".into(), 5, 1000),
    )
    .await
    .unwrap();
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::stopping(u.into(), b.into(), "task-1".into(), 5, 1050),
    )
    .await
    .unwrap();

    assert_eq!(
        repo.try_acquire_restart(u, b, "task-1", 1100)
            .await
            .unwrap(),
        StartClaim::Acquired,
        "the STOPPED event of a restart-stopped task claims the relaunch"
    );
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Starting);
    assert_eq!(rt.task_id, None);
    assert_eq!(rt.version, 6, "restart counter bumped");

    // A duplicate STOPPED(task-1) finds the id cleared and is refused.
    assert_ne!(
        repo.try_acquire_restart(u, b, "task-1", 1101)
            .await
            .unwrap(),
        StartClaim::Acquired
    );
}

/// The observed `Stopping` write is identity-guarded: it marks the task it
/// actually stopped, but must NEVER clobber a newer generation (a restart lock a
/// concurrent reconcile just claimed, which clears the id and bumps the version).
/// A stale StopBot snapshot clobbering that lock would orphan the relaunched task
/// and break the runtime-row mirror the no-double-run invariant depends on.
#[tokio::test]
async fn stopping_write_is_identity_guarded() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let (u, b) = ("user-1", "stop-bot");

    // task-1 is running.
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-1".into(), 1, 1000),
    )
    .await
    .unwrap();

    // POSITIVE: a Stopping write for the CURRENT task is honoured.
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::stopping(u.into(), b.into(), "task-1".into(), 1, 1100),
    )
    .await
    .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Stopping);
    assert_eq!(rt.task_id.as_deref(), Some("task-1"));

    // Reset to running, then a concurrent restart claim supersedes task-1: the row
    // becomes `starting` with the id cleared and the version bumped.
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-1".into(), 1, 1200),
    )
    .await
    .unwrap();
    assert_eq!(
        repo.try_acquire_restart(u, b, "task-1", 1300)
            .await
            .unwrap(),
        StartClaim::Acquired
    );
    let claimed = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.phase, RuntimePhase::Starting);
    assert_eq!(claimed.task_id, None, "restart cleared the id");
    let claimed_version = claimed.version;

    // NEGATIVE (the regression guard): a stale StopBot Stopping write for the OLD
    // task-1 must NOT clobber the fresh restart lock.
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::stopping(u.into(), b.into(), "task-1".into(), 1, 9999),
    )
    .await
    .unwrap();
    let after = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.phase,
        RuntimePhase::Starting,
        "stale stopping must not clobber the restart lock"
    );
    assert_eq!(after.task_id, None, "the relaunch id is not orphaned");
    assert_eq!(after.version, claimed_version, "version untouched");
}

/// A `stopping` row settles only on the STOPPED of the task it is stopping. A
/// late STOPPED for a superseded task settling `stopping(Y)` would let a Run
/// pass the start lock's `stopped` clause while Y is still alive.
#[tokio::test]
async fn a_stopped_write_for_another_task_does_not_settle_a_stopping_row() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let (u, b) = ("user-1", "superseded-bot");

    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-y".into(), 2, 2000),
    )
    .await
    .unwrap();
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::stopping(u.into(), b.into(), "task-y".into(), 2, 2100),
    )
    .await
    .unwrap();

    // STOPPED for the superseded task-x, both older and newer than the stamp.
    for observed_at in [1500, 2200] {
        BotRuntimeRepository::settle_stopped(&repo, u, b, "task-x", 2, observed_at)
            .await
            .unwrap();
        let rt = BotRuntimeRepository::find(&repo, u, b)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            rt.phase,
            RuntimePhase::Stopping,
            "STOPPED(task-x) at {observed_at} must not settle stopping(task-y)"
        );
        assert_eq!(rt.task_id.as_deref(), Some("task-y"));
    }
    // A stopped write that names no task does not settle it either.
    BotRuntimeRepository::record(&repo, &BotRuntime::stopped(u.into(), b.into(), 2, 2200))
        .await
        .unwrap();
    assert_eq!(
        BotRuntimeRepository::find(&repo, u, b)
            .await
            .unwrap()
            .unwrap()
            .phase,
        RuntimePhase::Stopping
    );
    assert_eq!(
        repo.try_acquire_start(u, b, 2300, 600).await.unwrap(),
        StartClaim::AlreadyStopping,
        "a Run still waits for task-y"
    );

    // task-y's own STOPPED settles it.
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-y", 2, 2150)
        .await
        .unwrap();
    let settled = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(settled.phase, RuntimePhase::Stopped);
    assert_eq!(settled.task_id, None);
}

/// A stopped write for task X leaves every row that has moved past X: a launch
/// claim with no task id yet, or a later task's `running` row, whatever the
/// stamps say. Settling either would let a Run pass the start lock's `stopped`
/// clause beside the launch or the live task.
#[tokio::test]
async fn a_stopped_write_for_another_task_leaves_a_claim_or_a_later_running_row() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let (u, b) = ("user-1", "claimed-bot");

    // task-x exited and the Lambda claimed the restart: starting, id cleared.
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-x".into(), 3, 1000),
    )
    .await
    .unwrap();
    assert_eq!(
        repo.try_acquire_restart(u, b, "task-x", 2000)
            .await
            .unwrap(),
        StartClaim::Acquired
    );

    // A gone-task stop for task-x stamped a few seconds later.
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-x", 3, 2005)
        .await
        .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        rt.phase,
        RuntimePhase::Starting,
        "STOPPED(task-x) must not settle the restart claim"
    );
    assert_eq!(
        repo.try_acquire_start(u, b, 2010, 600).await.unwrap(),
        StartClaim::AlreadyStarting,
        "a Run still waits for the claimed launch"
    );

    // The replacement is attached and comes up; a task-x stop stamped after
    // its RUNNING.
    repo.attach_started_task(u, b, "task-y").await.unwrap();
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-y".into(), 4, 2100),
    )
    .await
    .unwrap();
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-x", 4, 2200)
        .await
        .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        rt.phase,
        RuntimePhase::Running,
        "STOPPED(task-x) must not settle running(task-y)"
    );
    assert_eq!(rt.task_id.as_deref(), Some("task-y"));

    // task-y's own STOPPED settles it, even with an older stamp.
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-y", 4, 2050)
        .await
        .unwrap();
    assert_eq!(
        BotRuntimeRepository::find(&repo, u, b)
            .await
            .unwrap()
            .unwrap()
            .phase,
        RuntimePhase::Stopped
    );

    // A stopped row moves only forward: an older STOPPED leaves its stamp.
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-y", 4, 1900)
        .await
        .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.observed_at, 2050);
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-y", 4, 2300)
        .await
        .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.observed_at, 2300);

    // A Run's launch with its id attached: task-x's STOPPED leaves starting(task-w).
    assert_eq!(
        repo.try_acquire_start(u, b, 3000, 600).await.unwrap(),
        StartClaim::Acquired
    );
    repo.attach_started_task(u, b, "task-w").await.unwrap();
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-x", 4, 3005)
        .await
        .unwrap();
    let rt = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rt.phase, RuntimePhase::Starting);
    assert_eq!(rt.task_id.as_deref(), Some("task-w"));
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-w", 4, 3010)
        .await
        .unwrap();
    assert_eq!(
        BotRuntimeRepository::find(&repo, u, b)
            .await
            .unwrap()
            .unwrap()
            .phase,
        RuntimePhase::Stopped
    );
}

/// The STOPPED of the task a `stopping` row names settles it, even when the row
/// was stamped in the future by a clock-ahead telebot; otherwise a dropped
/// settlement would leave the row stuck `stopping` (there is no sweeper). A stale
/// STOPPED must still NOT clobber a genuinely newer `running` row.
#[tokio::test]
async fn terminal_stopped_settles_future_stamped_stopping() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());
    let (u, b) = ("user-1", "settle-bot");

    // Running task-1 at ua=4000, then a Stopping stamped in the FUTURE (ua=5000).
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-1".into(), 1, 4000),
    )
    .await
    .unwrap();
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::stopping(u.into(), b.into(), "task-1".into(), 1, 5000),
    )
    .await
    .unwrap();
    assert_eq!(
        BotRuntimeRepository::find(&repo, u, b)
            .await
            .unwrap()
            .unwrap()
            .phase,
        RuntimePhase::Stopping
    );

    // A terminal STOPPED with an EARLIER observed_at still settles it.
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-1", 1, 3000)
        .await
        .unwrap();
    let settled = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        settled.phase,
        RuntimePhase::Stopped,
        "STOPPED settles a future-stamped stopping row"
    );
    assert_eq!(settled.task_id, None);

    // Guard: a stale STOPPED must NOT clobber a genuinely newer RUNNING row.
    BotRuntimeRepository::record(
        &repo,
        &BotRuntime::running(u.into(), b.into(), "task-2".into(), 2, 6000),
    )
    .await
    .unwrap();
    BotRuntimeRepository::settle_stopped(&repo, u, b, "task-1", 2, 3500)
        .await
        .unwrap();
    let still = BotRuntimeRepository::find(&repo, u, b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        still.phase,
        RuntimePhase::Running,
        "a stale stopped must not clobber a newer running row"
    );
    assert_eq!(still.task_id.as_deref(), Some("task-2"));
}

/// Config-switch timeline: `record` appends per-bot events and `list_for_bot`
/// returns them chronologically, scoped to the bot by a `begins_with(sk, …)`
/// key-condition. Validated against real DynamoDB Local because a malformed
/// key-condition expression surfaces only as a runtime ValidationException, not
/// a compile error. Also guards that `config_switch#` rows never leak into the
/// bot listing.
#[tokio::test]
async fn config_switch_record_and_list() {
    let Some(db) = common::dynamo::start().await else {
        return; // Docker unavailable: skip gracefully.
    };
    let repo = DynamoBotRepository::new(db.client.clone(), db.table.clone());

    // Two switches for alpha-bot, recorded out of chronological order …
    ConfigSwitchRepository::record(
        &repo,
        &ConfigSwitchEvent::template(
            "user-1".into(),
            "alpha-bot".into(),
            "grid-v2".into(),
            Some("2".into()),
            1_700_000_200,
        ),
    )
    .await
    .expect("record switch should succeed");
    ConfigSwitchRepository::record(
        &repo,
        &ConfigSwitchEvent::template(
            "user-1".into(),
            "alpha-bot".into(),
            "grid-v1".into(),
            None,
            1_700_000_100,
        ),
    )
    .await
    .expect("record switch should succeed");
    // … and one for a DIFFERENT bot in the same partition (must be excluded).
    ConfigSwitchRepository::record(
        &repo,
        &ConfigSwitchEvent::template(
            "user-1".into(),
            "beta-bot".into(),
            "dca".into(),
            None,
            1_700_000_150,
        ),
    )
    .await
    .expect("record switch should succeed");

    // list_for_bot returns only alpha-bot's events, oldest first.
    let events = repo
        .list_for_bot("user-1", "alpha-bot")
        .await
        .expect("list_for_bot should not error");
    assert_eq!(events.len(), 2, "only alpha-bot's two switches");
    assert_eq!(events[0].template_name, "grid-v1");
    assert_eq!(events[0].applied_at, 1_700_000_100);
    assert_eq!(events[0].template_version, None);
    assert_eq!(events[0].kind, ConfigSwitchKind::Template);
    assert_eq!(events[1].template_name, "grid-v2");
    assert_eq!(events[1].applied_at, 1_700_000_200);
    assert_eq!(events[1].template_version, Some("2".to_string()));

    // A bot with no switches yields an empty timeline (absence, not error).
    let none = repo
        .list_for_bot("user-1", "no-such-bot")
        .await
        .expect("list_for_bot should not error");
    assert!(none.is_empty());

    // config_switch# rows must NOT leak into the bot listing: save a real bot,
    // then confirm find_by_user_id returns exactly it despite the switch rows
    // sharing the partition.
    let bot = Bot::create(
        "user-1".to_string(),
        Exchange::Bybit,
        "alpha-bot".to_string(),
        "ak".to_string(),
        "sk".to_string(),
        1_700_000_000,
    );
    repo.save(&bot).await.expect("save should succeed");
    let bots = repo
        .find_by_user_id("user-1")
        .await
        .expect("find_by_user_id should not error");
    assert_eq!(
        bots.len(),
        1,
        "config_switch# rows must be skipped by bot listing"
    );
    assert_eq!(bots[0].id, "alpha-bot");
}
