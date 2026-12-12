use super::*;

use axum::{http::StatusCode, response::IntoResponse};

use crate::db::{
    entities::delegation_parent_budget as budget,
    service::app_metadata_service,
    test_helpers::{self, seed_conversation, seed_folder},
};

struct Fixture {
    ledger: Arc<DelegationLedger>,
    first: i32,
    second: i32,
    root: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let db = test_helpers::fresh_wal_pool(root.path()).await;
        let folder = seed_folder(&db, &root.path().to_string_lossy()).await;
        let first = seed_conversation(&db, folder, AgentType::Codex).await;
        let second = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let ledger = Arc::new(DelegationLedger::new(db.conn, root.path().to_owned()));
        Self {
            root,
            ledger,
            first,
            second,
        }
    }

    fn dir(&self, relative: &str) -> PathBuf {
        let path = self.root.path().join(relative);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    async fn metadata(&self, key: &str, value: &str) {
        app_metadata_service::upsert_value(&self.ledger.conn, key, value)
            .await
            .unwrap();
    }

    async fn parallel(&self, allow_same_agent: bool) {
        self.metadata(workspace_lease::PARALLEL_MODE_KEY, "true")
            .await;
        self.metadata(
            workspace_lease::PARALLEL_POLICY_KEY,
            &serde_json::json!({
                "mode": "parallel",
                "allow_same_agent": allow_same_agent,
            })
            .to_string(),
        )
        .await;
    }
}

fn request(parent: i32, connection: &str, path: &Path, request_id: &str) -> DelegationRequest {
    DelegationRequest {
        parent_connection_id: connection.into(),
        parent_conversation_id: parent,
        parent_tool_use_id: request_id.into(),
        agent_type: AgentType::Codex,
        task: "test admission".into(),
        working_dir: Some(path.to_string_lossy().into_owned()),
        requested_working_dir: None,
        external_handle: Some(request_id.into()),
        assistant: None,
        asked: None,
    }
}

async fn reserve(
    ledger: &Arc<DelegationLedger>,
    req: &DelegationRequest,
    scope: &str,
    access: WorkspaceAccess,
) -> Result<Reservation, AppCommandError> {
    let turn = ParentTurn {
        conversation_id: req.parent_conversation_id,
        key: Some(scope.into()),
        room: None,
    };
    ledger
        .reserve(
            uuid::Uuid::new_v4().to_string(),
            req,
            Some(&turn),
            None,
            access,
        )
        .await
}

fn new_task(result: Result<Reservation, AppCommandError>) -> Arc<DelegationAttempt> {
    let Reservation::New(task) = result.unwrap() else {
        panic!("expected new reservation")
    };
    task
}

async fn finish(ledger: &DelegationLedger, attempt: &DelegationAttempt) {
    ledger
        .finish(
            &attempt.id,
            attempt.epoch,
            &Terminal::canceled("test", None),
        )
        .await
        .unwrap()
        .unwrap();
}

async fn released(ledger: &DelegationLedger, attempt: &DelegationAttempt) {
    assert!(ledger.release(&attempt.id, attempt.epoch).await.unwrap());
}

#[tokio::test]
async fn delegation_capacity_is_per_parent_and_waits_for_terminal_release() {
    let f = Fixture::new().await;
    f.parallel(true).await;
    let a = request(f.first, "before-reconnect", &f.dir("a"), "a");
    let b = request(f.first, "after-reconnect", &f.dir("b"), "b");
    let c = request(f.first, "after-reconnect", &f.dir("c"), "c");
    // Independent SQLite connection pool and runtime ownership.
    let other_conn = sea_orm::Database::connect(format!(
        "sqlite:{}?mode=rw",
        f.root.path().join("source.db").display()
    ))
    .await
    .unwrap();
    let other = Arc::new(DelegationLedger::new(other_conn, f.root.path().to_owned()));
    let (first, second) = tokio::join!(
        reserve(&f.ledger, &a, "turn-1", WorkspaceAccess::Writable),
        reserve(&other, &b, "turn-2", WorkspaceAccess::Writable),
    );
    let first = new_task(first);
    let second = new_task(second);
    second
        .mark_running(91, Some("child-turn".into()))
        .await
        .unwrap();
    other
        .request_cancel(&second.id, second.epoch, "stopping")
        .await
        .unwrap();
    let full = reserve(&other, &c, "turn-2", WorkspaceAccess::Writable)
        .await
        .err()
        .unwrap();
    assert_eq!(full.code, AppErrorCode::ParentAtCapacity);
    assert_eq!(full.retryable, Some(true));
    finish(&f.ledger, &first).await;
    assert_eq!(
        reserve(&other, &c, "turn-2", WorkspaceAccess::Writable)
            .await
            .err()
            .unwrap()
            .code,
        AppErrorCode::ParentAtCapacity
    );
    released(&f.ledger, &first).await;
    new_task(reserve(&other, &c, "turn-2", WorkspaceAccess::Writable).await);
}

#[tokio::test]
async fn delegation_serial_rollout_and_same_agent_policy_apply_before_spawn() {
    let f = Fixture::new().await;
    f.metadata(
        workspace_lease::PARALLEL_POLICY_KEY,
        r#"{"mode":"parallel"}"#,
    )
    .await;
    let a = request(f.first, "one", &f.dir("a"), "a");
    let mut b = request(f.first, "one", &f.dir("b"), "b");
    let first = new_task(reserve(&f.ledger, &a, "turn", WorkspaceAccess::Writable).await);
    let dispatch = first.dispatch.as_ref().unwrap();
    assert_eq!(dispatch.requested_mode, "parallel");
    assert_eq!(dispatch.effective_mode, "serial");
    assert_eq!(
        dispatch.reason.as_deref(),
        Some("parallel_rollout_disabled")
    );
    f.parallel(false).await;
    let same_agent = reserve(&f.ledger, &b, "turn", WorkspaceAccess::Writable)
        .await
        .err()
        .unwrap();
    assert_eq!(
        same_agent.data.unwrap()["reason"],
        "same_agent_already_running"
    );
    b.agent_type = AgentType::ClaudeCode;
    f.metadata(
        workspace_lease::PARALLEL_POLICY_KEY,
        r#"{"mode":"serial","max_parallel":9,"allow_same_agent":true}"#,
    )
    .await;
    assert_eq!(
        reserve(&f.ledger, &b, "turn", WorkspaceAccess::Writable)
            .await
            .err()
            .unwrap()
            .code,
        AppErrorCode::ParentAtCapacity
    );
    f.parallel(false).await;
    new_task(reserve(&f.ledger, &b, "turn", WorkspaceAccess::Writable).await);
}

#[tokio::test]
async fn delegation_budget_is_atomic_idempotent_and_scoped() {
    let f = Fixture::new().await;
    f.parallel(true).await;
    f.metadata(workspace_lease::PARENT_BUDGET_LIMIT_KEY, "1")
        .await;
    let a = request(f.first, "before", &f.dir("a"), "stable-request");
    let b = request(f.first, "after", &f.dir("b"), "new-request");
    let (first, replay) = tokio::join!(
        reserve(&f.ledger, &a, "round", WorkspaceAccess::Writable),
        reserve(&f.ledger, &a, "round", WorkspaceAccess::Writable),
    );
    let (first, replay) = match (first.unwrap(), replay.unwrap()) {
        (Reservation::New(task), Reservation::Existing(row))
        | (Reservation::Existing(row), Reservation::New(task)) => (task, row),
        _ => panic!("only one reservation per request id"),
    };
    assert_eq!(replay.task_id, first.id);
    assert_eq!(
        reserve(&f.ledger, &a, "round", WorkspaceAccess::AdvisoryReadOnly)
            .await
            .err()
            .unwrap()
            .code,
        AppErrorCode::IdempotencyConflict
    );
    let mut changed = a.clone();
    changed.task = "different task".into();
    assert_eq!(
        reserve(&f.ledger, &changed, "round", WorkspaceAccess::Writable)
            .await
            .err()
            .unwrap()
            .code,
        AppErrorCode::IdempotencyConflict,
    );
    finish(&f.ledger, &first).await;
    released(&f.ledger, &first).await;
    let exhausted = reserve(&f.ledger, &b, "round", WorkspaceAccess::Writable)
        .await
        .err()
        .unwrap();
    assert_eq!(exhausted.code, AppErrorCode::ParentBudgetExhausted);
    assert_eq!(exhausted.retryable, Some(false));
    let row = budget::Entity::find_by_id((f.first, "round".to_owned()))
        .one(&f.ledger.conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((row.budget_used, row.budget_limit), (1, 1));
    new_task(reserve(&f.ledger, &b, "next-round", WorkspaceAccess::Writable).await);
}

#[tokio::test]
async fn workspace_lease_is_cross_parent_and_conflicts_in_both_overlap_directions() {
    let f = Fixture::new().await;
    f.parallel(true).await;
    let root = f.dir("Repo");
    let sub = f.dir("Repo/sub");
    let a = request(f.first, "one", &root, "a");
    let first = new_task(reserve(&f.ledger, &a, "round", WorkspaceAccess::Writable).await);
    for path in [&root, &sub] {
        let b = request(f.second, "two", path, "b");
        for access in [WorkspaceAccess::Writable, WorkspaceAccess::EnforcedReadOnly] {
            let error = reserve(&f.ledger, &b, "round", access).await.err().unwrap();
            assert_eq!(error.code, AppErrorCode::WorkspaceLeaseConflict);
            let data = error.data.unwrap();
            assert_eq!(data["holder_id"], first.id);
            assert_eq!(data["holder_mode"], "write");
            assert_eq!(data["conflict_resource"], "checkout");
            assert_eq!(data["suggestion"], "use_isolated_worktree");
        }
    }
    #[cfg(windows)]
    {
        let alias = request(f.second, "two", &root.with_file_name("rEPO"), "case-alias");
        assert_eq!(
            reserve(&f.ledger, &alias, "round", WorkspaceAccess::Writable)
                .await
                .err()
                .unwrap()
                .code,
            AppErrorCode::WorkspaceLeaseConflict
        );
    }
    // Path-component boundary: "Repository" is outside "Repo".
    let independent = request(f.first, "one", &f.dir("Repository"), "outside");
    new_task(reserve(&f.ledger, &independent, "round", WorkspaceAccess::Writable).await);
    assert!(
        budget::Entity::find_by_id((f.second, "round".to_owned()))
            .one(&f.ledger.conn)
            .await
            .unwrap()
            .is_none(),
        "conflicts must roll back the budget charge"
    );
    finish(&f.ledger, &first).await;
    released(&f.ledger, &first).await;
    let descendant = request(f.second, "two", &sub, "sub");
    let read = WorkspaceAccess::classify(true, true);
    new_task(reserve(&f.ledger, &descendant, "round", read).await);
    let ancestor = request(f.first, "one", &root, "parent");
    let error = reserve(&f.ledger, &ancestor, "round", WorkspaceAccess::Writable)
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, AppErrorCode::WorkspaceLeaseConflict);
    assert_eq!(error.data.unwrap()["holder_mode"], "read");
}

#[tokio::test]
async fn workspace_lease_allows_enforced_readers_and_downgrades_advisory_read_only() {
    let f = Fixture::new().await;
    f.parallel(true).await;
    let root = f.dir("review");
    let read = WorkspaceAccess::classify(true, true);
    let a = request(f.first, "one", &root, "read-1");
    let b = request(f.second, "two", &root, "read-2");
    let first = new_task(reserve(&f.ledger, &a, "round", read).await);
    let second = new_task(reserve(&f.ledger, &b, "round", read).await);
    for task in [&first, &second] {
        finish(&f.ledger, task).await;
        released(&f.ledger, task).await;
    }
    for agent in [
        AgentType::Codex,
        AgentType::ClaudeCode,
        AgentType::OpenCode,
        AgentType::WorkBuddy,
        AgentType::CodeBuddy,
        AgentType::Gemini,
        AgentType::Antigravity,
    ] {
        let mut a = request(f.first, "one", &root, agent.as_wire().as_ref());
        a.agent_type = agent;
        let access = WorkspaceAccess::classify(true, false);
        let task = new_task(reserve(&f.ledger, &a, "advisory", access).await);
        let receipt = task.dispatch.as_ref().unwrap();
        assert_eq!(receipt.requested_mode, "read");
        assert_eq!(receipt.effective_mode, "write");
        assert_eq!(
            receipt.reason.as_deref(),
            Some("sandbox_not_enforced_fail_closed")
        );
        let stored = f.ledger.get(&task.id).await.unwrap().unwrap();
        assert!(report(&stored)
            .message
            .unwrap()
            .contains("exclusive write lease"));
        let error = reserve(
            &f.ledger,
            &request(f.second, "two", &root, "conflict"),
            "advisory",
            read,
        )
        .await
        .err()
        .unwrap();
        assert_eq!(error.data.unwrap()["holder_mode"], "write");
        finish(&f.ledger, &task).await;
        released(&f.ledger, &task).await;
    }
}

#[tokio::test]
async fn workspace_lease_holds_foreground_workspace_until_confirmed_release() {
    let f = Fixture::new().await;
    let cwd = f.dir("repo");
    let a = request(f.first, "parent", &cwd, "a");
    let pid = Arc::new(AtomicU32::new(std::process::id()));
    let mut guard = f
        .ledger
        .reserve_foreground(
            cwd.clone(),
            None,
            format!("conv:{}:one:turn:0", f.second),
            pid.clone(),
        )
        .await
        .unwrap();
    guard.identify().await.unwrap();
    guard.handed_off();
    drop(guard);
    let conflict = reserve(&f.ledger, &a, "round", WorkspaceAccess::Writable)
        .await
        .err()
        .unwrap();
    assert_eq!(conflict.code, AppErrorCode::WorkspaceLeaseConflict);
    assert_eq!(conflict.data.unwrap()["holder_kind"], "foreground");
    pid.store(0, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match reserve(&f.ledger, &a, "round", WorkspaceAccess::Writable).await {
                Ok(Reservation::New(_)) => break,
                Err(error) if error.code == AppErrorCode::WorkspaceLeaseConflict => {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                _ => panic!("unexpected admission outcome"),
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn workspace_lease_accounts_for_shared_git_metadata_in_linked_worktrees() {
    let f = Fixture::new().await;
    let main = f.dir("main");
    for name in ["left", "right"] {
        let metadata = f.dir(&format!("main/.git/worktrees/{name}"));
        std::fs::write(
            f.dir(name).join(".git"),
            format!("gitdir: ../main/.git/worktrees/{name}"),
        )
        .unwrap();
        std::fs::write(metadata.join("commondir"), "../..").unwrap();
    }
    let left = f.dir("left/sub");
    let right = f.dir("right/sub");
    let independent = f.dir("clone");
    f.dir("clone/.git");
    let a = request(f.first, "one", &left, "a");
    let first = new_task(reserve(&f.ledger, &a, "turn", WorkspaceAccess::Writable).await);
    for (path, request_id) in [(&right, "b"), (&main, "main")] {
        let req = request(f.second, "two", path, request_id);
        let error = reserve(&f.ledger, &req, "turn", WorkspaceAccess::Writable)
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, AppErrorCode::WorkspaceLeaseConflict);
        let data = error.data.unwrap();
        assert_eq!(data["conflict_resource"], "git_common_dir");
        assert_eq!(data["suggestion"], "use_isolated_clone_or_queue");
    }
    let req = request(f.second, "two", &independent, "independent");
    new_task(reserve(&f.ledger, &req, "turn", WorkspaceAccess::Writable).await);
    assert!(f
        .ledger
        .get(&first.id)
        .await
        .unwrap()
        .unwrap()
        .released_at
        .is_none());
}

#[tokio::test]
async fn workspace_lease_allows_one_child_of_the_foreground_parent() {
    let f = Fixture::new().await;
    let repo = f.dir("repo");
    let mut foreground = f
        .ledger
        .reserve_foreground(
            repo.clone(),
            None,
            format!("conv:{}:parent:turn:0", f.first),
            Arc::new(AtomicU32::new(0)),
        )
        .await
        .unwrap();
    let req = request(f.first, "parent", &repo, "first-child");
    let child = new_task(reserve(&f.ledger, &req, "parent:turn:0", WorkspaceAccess::Writable).await);
    child.mark_running(f.second, Some("child:turn:0".into())).await.unwrap();
    let sibling = request(f.first, "parent", &repo, "sibling");
    let error = reserve(&f.ledger, &sibling, "parent:turn:0", WorkspaceAccess::Writable)
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, AppErrorCode::WorkspaceLeaseConflict);
    assert_eq!(error.data.unwrap()["holder_id"], child.id);

    foreground.finish().await;
    let next = f
        .ledger
        .reserve_foreground(
            repo.clone(),
            None,
            format!("conv:{}:parent:turn:1", f.first),
            Arc::new(AtomicU32::new(0)),
        )
        .await
        .err()
        .unwrap();
    assert_eq!(next.code, AppErrorCode::WorkspaceLeaseConflict);
    assert_eq!(next.data.unwrap()["holder_id"], child.id);

    finish(&f.ledger, &child).await;
    released(&f.ledger, &child).await;
    let mut next = f
        .ledger
        .reserve_foreground(
            repo.clone(),
            None,
            format!("conv:{}:parent:turn:1", f.first),
            Arc::new(AtomicU32::new(0)),
        )
        .await
        .unwrap();
    let row = f.ledger.get(&child.id).await.unwrap().unwrap();
    let host_tools = crate::acp::host_tools_policy::HostToolsPolicy::Agent;
    let error = f
        .ledger
        .resume(&row, None, None, repo.clone(), WorkspaceAccess::Writable, host_tools)
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, AppErrorCode::WorkspaceLeaseConflict);
    let turn = ParentTurn {
        conversation_id: f.first,
        key: Some("parent:turn:1".into()),
        room: None,
    };
    let resumed = f
        .ledger
        .resume(&row, Some(&turn), None, repo, WorkspaceAccess::Writable, host_tools)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.id, child.id);
    let row = f.ledger.get(&resumed.id).await.unwrap().unwrap();
    let spec: serde_json::Value = serde_json::from_str(row.task_spec_json.as_deref().unwrap()).unwrap();
    assert_eq!(spec["attempt_host_tools_policies"]["2"], "agent");
    next.finish().await;
}

#[tokio::test]
async fn workspace_lease_rejects_delegation_from_the_previous_foreground_turn() {
    let f = Fixture::new().await;
    let repo = f.dir("repo");
    let holder_id = format!("conv:{}:parent:turn:1", f.first);
    let mut foreground = f
        .ledger
        .reserve_foreground(
            repo.clone(),
            None,
            holder_id.clone(),
            Arc::new(AtomicU32::new(0)),
        )
        .await
        .unwrap();
    let req = request(f.first, "parent", &repo, "delayed-child");
    let error = reserve(&f.ledger, &req, "parent:turn:0", WorkspaceAccess::Writable)
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, AppErrorCode::WorkspaceLeaseConflict);
    assert_eq!(error.data.as_ref().unwrap()["holder_id"], holder_id);
    assert_eq!(error.into_response().status(), StatusCode::CONFLICT);
    foreground.finish().await;
}

#[tokio::test]
async fn workspace_lease_rejects_the_same_parent_from_a_different_owner() {
    let f = Fixture::new().await;
    let repo = f.dir("repo");
    let writer = Arc::new(DelegationLedger::new(
        f.ledger.conn.clone(),
        f.root.path().to_owned(),
    ));
    let mut foreground = writer
        .reserve_foreground(
            repo.clone(),
            None,
            format!("conv:{}:parent:turn:0", f.first),
            Arc::new(AtomicU32::new(0)),
        )
        .await
        .unwrap();
    let req = request(f.first, "parent", &repo, "child");
    let error = reserve(&f.ledger, &req, "parent:turn:0", WorkspaceAccess::Writable)
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, AppErrorCode::WorkspaceLeaseConflict);
    foreground.finish().await;
    new_task(reserve(&f.ledger, &req, "parent:turn:0", WorkspaceAccess::Writable).await);
}

#[tokio::test]
async fn workspace_lease_allows_the_room_leads_first_child_and_serializes_shared_wiki() {
    use crate::group_chat::{self, room_run::RoomRunSource};
    use crate::web::event_bridge::EventEmitter;

    let f = Fixture::new().await;
    let room = group_chat::test_prompt_room(f.root.path(), None, None);
    let binding = group_chat::ensure_group_chat_binding(
        f.ledger.conn.clone(),
        EventEmitter::Noop,
        f.root.path().to_owned(),
        room.id.clone(),
    )
    .await
    .unwrap();
    let source = RoomRunSource {
        conn: f.ledger.conn.clone(),
        data_dir: f.root.path().to_owned(),
        room_id: room.id.clone(),
    };
    let mut foreground = f
        .ledger
        .reserve_foreground(
            f.dir("lead"),
            Some(&room.id),
            format!("conv:{}:lead:turn:0", binding.conversation_id),
            Arc::new(AtomicU32::new(0)),
        )
        .await
        .unwrap();
    let run = source
        .begin(EventEmitter::Noop, None, None, foreground.group_id())
        .await
        .unwrap();
    let turn = ParentTurn {
        conversation_id: binding.conversation_id,
        key: Some("lead:turn:0".into()),
        room: Some(DelegationRoom {
            room_id: room.id,
            run_id: run.run_id.clone(),
            generation: run.generation,
        }),
    };
    let req = request(turn.conversation_id, "lead", &f.dir("first"), "first");
    let child = new_task(
        f.ledger
            .reserve(
                "first".into(),
                &req,
                Some(&turn),
                None,
                WorkspaceAccess::Writable,
            )
            .await,
    );
    let req = request(turn.conversation_id, "lead", &f.dir("second"), "second");
    let error = f
        .ledger
        .reserve(
            "second".into(),
            &req,
            Some(&turn),
            None,
            WorkspaceAccess::Writable,
        )
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, AppErrorCode::WorkspaceLeaseConflict);
    let data = error.data.unwrap();
    assert_eq!(data["holder_id"], child.id);
    assert_eq!(data["conflict_resource"], "wiki");
    assert_eq!(data["suggestion"], "wait_for_release");
    foreground.finish().await;
    run.finish("end_turn").await;
}

#[tokio::test]
async fn workspace_lease_uses_sqlite_even_while_an_old_room_lock_is_held() {
    let f = Fixture::new().await;
    let room = crate::group_chat::test_prompt_room(f.root.path(), None, None);
    let room_lock = lock_delegation_room(f.root.path(), &room.id).await.unwrap();
    let first = f.ledger.reserve_foreground(
        f.dir("room-workspace"),
        Some(&room.id),
        "conn:room:turn:0".into(),
        Arc::new(AtomicU32::new(0)),
    );
    let mut first = tokio::time::timeout(Duration::from_secs(2), first)
        .await.expect("the old room lock is not an admission gate").unwrap();
    let other = f.ledger.reserve_foreground(
        f.dir("independent"),
        None,
        "conn:other:turn:0".into(),
        Arc::new(AtomicU32::new(0)),
    );
    let mut other = tokio::time::timeout(Duration::from_secs(2), other)
        .await
        .expect("a busy room must not block other workspaces")
        .unwrap();
    other.finish().await;
    first.finish().await;
    drop(room_lock);
}

#[tokio::test]
async fn workspace_lease_recovers_unsent_foreground_after_owner_exit() {
    let f = Fixture::new().await;
    let writer = DelegationLedger::new(f.ledger.conn.clone(), f.root.path().to_owned());
    writer.ensure_owner().unwrap();
    for (name, identity) in [
        ("legacy-null", None),
        ("unsent", Some(PRE_HANDOFF)),
        ("launching", Some(LAUNCHING)),
    ] {
        let workspace = Workspace::resolve(f.dir(name), None).await.unwrap();
        let tx = workspace_lease::begin_write(&f.ledger.conn).await.unwrap();
        workspace
            .insert(
                &tx,
                &LeaseHolder {
                    kind: FOREGROUND,
                    id: &format!("conn:{name}:turn:0"),
                    group_id: name,
                    owner: &writer.owner_id,
                    process_identity_json: identity,
                },
                WorkspaceAccess::Writable,
                &now(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let active = || lease::Entity::find().filter(lease::Column::ReleasedAt.is_null());
    f.ledger.reconcile_foreground_leases().await.unwrap();
    assert_eq!(active().count(&f.ledger.conn).await.unwrap(), 3);
    drop(writer);
    f.ledger.reconcile_foreground_leases().await.unwrap();
    let remaining = active().all(&f.ledger.conn).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        remaining[0].process_identity_json.as_deref(),
        Some(LAUNCHING)
    );
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn workspace_lease_recovers_a_queued_foreground_with_a_live_driver() {
    let f = Fixture::new().await;
    let writer = Arc::new(DelegationLedger::new(
        f.ledger.conn.clone(),
        f.root.path().to_owned(),
    ));
    let driver_pid = std::process::id();
    let guard = writer
        .reserve_foreground(
            f.dir("repo"),
            None,
            "conn:reused:turn:1".into(),
            Arc::new(AtomicU32::new(driver_pid)),
        )
        .await
        .unwrap();
    // Drop outside Tokio so no graceful release runs, then lose the owner lock.
    std::thread::spawn(move || drop(guard)).join().unwrap();
    drop(writer);

    let row = lease::Entity::find()
        .filter(lease::Column::ReleasedAt.is_null())
        .one(&f.ledger.conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.process_identity_json.as_deref(), Some(PRE_HANDOFF));
    f.ledger.reconcile_foreground(&row).await.unwrap();
    let recovered = lease::Entity::find_by_id(row.lease_id)
        .one(&f.ledger.conn)
        .await
        .unwrap()
        .unwrap();
    assert!(recovered.released_at.is_some());
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn workspace_lease_rejects_a_live_legacy_task_with_a_relative_path() {
    let f = Fixture::new().await;
    let writer = DelegationLedger::new(f.ledger.conn.clone(), f.root.path().to_owned());
    writer.ensure_owner().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let identity = ExecutionIdentity::capture(std::process::id())
        .unwrap()
        .unwrap();
    task::ActiveModel {
        task_id: Set(id.clone()),
        parent_conversation_id: Set(f.first),
        parent_turn_key: Set("old-parent:turn:0".into()),
        agent_type: Set("codex".into()),
        workspace_key: Set(Some(".".into())),
        root_task_id: Set(id.clone()),
        status: Set("running".into()),
        owner_instance: Set(Some(writer.owner_id.clone())),
        execution_identity_json: Set(Some(serde_json::to_string(&identity).unwrap())),
        created_at: Set(now()),
        updated_at: Set(now()),
        ..Default::default()
    }
    .insert(&f.ledger.conn)
    .await
    .unwrap();
    drop(writer);

    let req = request(f.second, "new-parent", &f.dir("repo"), "new-task");
    let error = reserve(
        &f.ledger,
        &req,
        "new-parent:turn:0",
        WorkspaceAccess::Writable,
    )
    .await
    .err()
    .unwrap();
    assert_eq!(error.code, AppErrorCode::WorkspaceLeaseConflict);
    let data = error.data.as_ref().unwrap();
    assert_eq!(data["holder_kind"], "delegation");
    assert_eq!(data["holder_id"], id);
    assert_eq!(data["conflict_resource"], "checkout");
    assert_eq!(error.into_response().status(), StatusCode::CONFLICT);
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn workspace_lease_recovery_probes_pid_without_stealing_live_execution() {
    verify_live_orphan_recovery(false).await;
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn workspace_lease_recovery_backfills_a_live_stage_six_writer() {
    verify_live_orphan_recovery(true).await;
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
async fn verify_live_orphan_recovery(legacy_without_lease: bool) {
    let f = Fixture::new().await;
    let path = f.dir("workspace");
    let writer = Arc::new(DelegationLedger::new(
        f.ledger.conn.clone(),
        f.root.path().to_owned(),
    ));
    let req = request(f.first, "old-parent", &path, "old-task");
    let old = new_task(reserve(&writer, &req, "old-turn", WorkspaceAccess::Writable).await);
    old.arm_workspace().await.unwrap();
    #[cfg(windows)]
    let mut command = {
        let mut ping = tokio::process::Command::new("ping.exe");
        ping.args(["-n", "30", "127.0.0.1"])
            .creation_flags(0x08000000);
        ping
    };
    #[cfg(unix)]
    let mut command = {
        let mut sleep = tokio::process::Command::new("sleep");
        sleep.arg("30");
        sleep
    };
    let mut driver = command
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let identity = ExecutionIdentity::capture(driver.id().unwrap())
        .unwrap()
        .unwrap();
    old.persist_captured_execution(identity).await.unwrap();
    let task_id = old.id.clone();
    if legacy_without_lease {
        lease::Entity::delete_many()
            .filter(lease::Column::HolderTaskId.eq(&task_id))
            .exec(&f.ledger.conn)
            .await
            .unwrap();
        task::Entity::update_many()
            .col_expr(
                task::Column::WorkspaceKey,
                sea_orm::sea_query::Expr::value(path.to_string_lossy().into_owned()),
            )
            .filter(task::Column::TaskId.eq(&task_id))
            .exec(&f.ledger.conn)
            .await
            .unwrap();
    }
    drop(old);
    drop(writer);
    let req = request(f.second, "new-parent", &path, "new-task");
    let conflict = reserve(&f.ledger, &req, "new-turn", WorkspaceAccess::Writable)
        .await
        .err()
        .unwrap();
    assert_eq!(conflict.code, AppErrorCode::WorkspaceLeaseConflict);
    assert!(driver.try_wait().unwrap().is_none());
    assert!(f
        .ledger
        .get(&task_id)
        .await
        .unwrap()
        .unwrap()
        .released_at
        .is_none());
    driver.kill().await.unwrap();
    driver.wait().await.unwrap();
    let fresh = new_task(reserve(&f.ledger, &req, "new-turn", WorkspaceAccess::Writable).await);
    let previous = f.ledger.get(&task_id).await.unwrap().unwrap();
    assert_eq!(previous.stop_reason.as_deref(), Some("runtime_interrupted"));
    assert!(previous.released_at.is_some());
    let old = lease::Entity::find()
        .filter(lease::Column::HolderTaskId.eq(task_id))
        .one(&f.ledger.conn)
        .await
        .unwrap()
        .unwrap();
    let new = lease::Entity::find()
        .filter(lease::Column::HolderTaskId.eq(&fresh.id))
        .one(&f.ledger.conn)
        .await
        .unwrap()
        .unwrap();
    assert!(old.released_at.is_some());
    assert_eq!(new.fence, new.lease_id);
    assert!(new.fence > old.fence);
}
