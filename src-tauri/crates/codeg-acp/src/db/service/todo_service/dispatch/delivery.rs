use std::time::Duration;

use crate::acp::error::AcpError;
use crate::acp::types::{PromptInputBlock, PromptSendOutcome};
use crate::commands::{acp as acp_commands, conversation_ops as conversations};
use crate::db::service::{conversation_service, folder_service, work_task_service};
use crate::models::WorkTaskDraft;
use crate::web::event_bridge::emit_event_for_room;

use super::*;

fn reason(error: &AppCommandError) -> String {
    serde_json::to_value(error.code)
        .ok()
        .and_then(|code| code.as_str().map(str::to_owned))
        .unwrap_or_else(|| "task_execution_failed".into())
}

fn acp_error(error: AcpError) -> AppCommandError {
    error.command_error().unwrap_or_else(|| match error {
        AcpError::TurnInProgress => {
            AppCommandError::new(AppErrorCode::TurnInProgress, error.to_string())
        }
        AcpError::SdkNotInstalled(_) => {
            AppCommandError::new(AppErrorCode::DependencyMissing, error.to_string())
        }
        _ => AppCommandError::task_execution_failed(error.to_string()),
    })
}

pub(super) async fn deliver(
    runtime: GroupChatRuntime,
    row: StoredDispatch,
    owner: &str,
) -> Result<(), AppCommandError> {
    let id = &row.dispatch_id;
    if !claim(&runtime.conn, id, owner).await? {
        return Ok(());
    }
    let outcome = deliver_to_target(&runtime, &row).await;
    if let Err(error) = outcome {
        tracing::warn!(target: "codeg_lib::db::service::todo_service::dispatch::delivery", dispatch_id = id, error = %error, "TODO dispatch delivery failed");
        settle(
            &runtime.conn,
            id,
            "failed",
            Some(&reason(&error)),
            None,
            None,
        )
        .await?;
    }
    emit_receipt(&runtime, id).await
}

pub(super) async fn emit_receipt(runtime: &GroupChatRuntime, id: &str) -> Result<(), AppCommandError> {
    let receipt = get_dispatch(&runtime.conn, id).await?;
    let web_allowed = match &receipt.room_id {
        Some(room_id) => crate::group_chat::timeline::authorized_room(
            &GroupChatRuntime {
                web: true,
                ..runtime.clone()
            },
            room_id,
        )
        .await
        .is_ok(),
        None => true,
    };
    emit_event_for_room(
        &runtime.emitter,
        "todo://dispatch-changed",
        receipt,
        web_allowed,
    );
    Ok(())
}

async fn deliver_to_target(
    runtime: &GroupChatRuntime,
    row: &StoredDispatch,
) -> Result<(), AppCommandError> {
    let web_data_dir = runtime.web.then_some(runtime.data_dir.as_path());
    let snapshot: DispatchSnapshot = from_json(&row.snapshot_json)?;
    for path in &snapshot.attachment_paths {
        if runtime.web {
            check_web_path(&runtime.conn, web_data_dir, path).await?;
        }
    }
    match row.channel()? {
        TodoDispatchChannel::WorkTask => {
            if runtime.web {
                let target: TodoDispatchTarget = from_json(&row.target_json)?;
                let folder = target_folder(&runtime.conn, target.folder_id.unwrap(), true).await?;
                check_web_path(&runtime.conn, web_data_dir, &folder.path).await?;
            }
            return work_task(&runtime.conn, &runtime.emitter, row).await
        }
        TodoDispatchChannel::Assistant => {
            let target: TodoDispatchTarget = from_json(&row.target_json)?;
            let assistant_id = target.assistant_id.ok_or_else(|| {
                AppCommandError::database_error("Missing TODO assistant target")
            })?;
            if runtime.web {
                check_assistant(&runtime.conn, assistant_id, web_data_dir).await?;
            }
            (hooks()?.send_todo)(
                assistant_id,
                uuid::Uuid::parse_str(&row.dispatch_id)
                    .map_err(|err| AppCommandError::database_error(err.to_string()))?,
                snapshot.prompt,
                runtime.web,
            )
            .await?;
            return Ok(());
        }
        TodoDispatchChannel::ContinueConversation => {
            let room = snapshot.segment.as_ref().and_then(|segment| segment.room.as_ref()).is_some();
            continue_conversation(runtime, row, snapshot).await?;
            if room {
                // Only the correlated room delivery can confirm this receipt.
                return Ok(());
            }
        }
        TodoDispatchChannel::NewConversation => {
            let target: TodoDispatchTarget = from_json(&row.target_json)?;
            let agent = snapshot
                .agent_type
                .ok_or_else(|| AppCommandError::database_error("Missing TODO agent snapshot"))?;
            acp_commands::verify_agent_installed(agent)
                .await
                .map_err(acp_error)?;
            let created = new_conversation(runtime, row, &target, agent).await?;
            chat_prompt(runtime, row, created, agent, snapshot.prompt).await?;
        }
    }
    settle(&runtime.conn, &row.dispatch_id, "sent", None, None, None).await
}

pub(super) async fn work_task(
    db: &DatabaseConnection,
    emitter: &EventEmitter,
    row: &StoredDispatch,
) -> Result<(), AppCommandError> {
    let target: TodoDispatchTarget = from_json(&row.target_json)?;
    let snapshot: DispatchSnapshot = from_json(&row.snapshot_json)?;
    let folder_id = target
        .folder_id
        .ok_or_else(|| AppCommandError::database_error("Missing TODO task folder"))?;
    let title = if snapshot.task_title.trim().is_empty() {
        row.goal_title_snapshot.clone()
    } else {
        snapshot.task_title
    };
    let draft = WorkTaskDraft {
        folder_id,
        title,
        config: serde_json::json!({
            "prompt_blocks": [{ "type": "text", "text": snapshot.prompt }],
            "display_text": snapshot.prompt,
            "config_values": {},
        }),
    };
    let info = work_task_service::create_for_todo_dispatch(
        db,
        draft,
        work_task_service::WorkTaskTodoLink {
            dispatch_id: &row.dispatch_id,
            goal_id: &row.goal_id,
            subgoal_id: row.subgoal_id.as_deref(),
            goal_title_snapshot: &row.goal_title_snapshot,
        },
    )
    .await?;
    if let Some(hooks) = HOOKS.get() {
        (hooks.announce_created_task)(emitter, &info);
    }
    Ok(())
}

async fn new_conversation(
    runtime: &GroupChatRuntime,
    row: &StoredDispatch,
    target: &TodoDispatchTarget,
    agent: AgentType,
) -> Result<conversation::Model, AppCommandError> {
    let project = match target.folder_id {
        Some(id) => Some(target_folder(&runtime.conn, id, false).await?),
        None => None,
    };
    let web_data_dir = runtime.web.then_some(runtime.data_dir.as_path());
    if let Some(project) = &project {
        check_web_path(&runtime.conn, web_data_dir, &project.path).await?;
    }
    let branch = match &project {
        Some(project) => conversations::detect_git_branch(&project.path).await,
        None => None,
    };
    let scratch = match project {
        None => {
            if let Some(dir) = web_data_dir {
                ensure_web_path_allowed(&runtime.conn, dir, &dir.join("chat-sessions")).await?;
            }
            Some(conversations::create_chat_dir_core(&runtime.data_dir)?)
        }
        Some(_) => None,
    };
    let tx = writer(&runtime.conn).await?;
    let title = Some(row.goal_title_snapshot.clone());
    let created = match project {
        Some(project) => {
            let current = target_folder(&tx, project.id, false).await?;
            if current.path != project.path {
                return Err(AppCommandError::new(
                    AppErrorCode::SessionBusy,
                    "The TODO target workspace changed",
                ));
            }
            check_web_path(&tx, web_data_dir, &current.path).await?;
            conversation_service::create(&tx, project.id, agent, title, branch).await?
        }
        None => {
            let path = scratch.as_deref().ok_or_else(|| {
                AppCommandError::database_error("Missing TODO Chat working directory")
            })?;
            let folder = folder_service::add_chat_folder(&tx, path).await?;
            conversation_service::create_chat(&tx, folder.id, agent, title, None).await?
        }
    };
    bind_conversation_in(&tx, row, created.id, Some(created.folder_id)).await?;
    tx.commit().await.map_err(DbError::from)?;
    conversations::emit_conversation_upsert(&runtime.emitter, &runtime.conn, created.id).await;
    emit_link_change(&runtime.conn, &runtime.emitter, &row.goal_id).await;
    Ok(created)
}

async fn continue_conversation(
    runtime: &GroupChatRuntime,
    row: &StoredDispatch,
    snapshot: DispatchSnapshot,
) -> Result<(), AppCommandError> {
    let segment = snapshot.segment.ok_or_else(|| {
        AppCommandError::database_error("Missing original TODO conversation snapshot")
    })?;
    let tx = writer(&runtime.conn).await?;
    let current = continuation(&tx, &row.goal_id, segment.conversation_id).await?;
    if current.folder_id != segment.folder_id
        || current.session_id != segment.session_id
        || current.agent_type != segment.agent_type
        || current.room != segment.room
    {
        return Err(AppCommandError::new(
            AppErrorCode::GroupChatSessionChanged,
            "The original conversation segment changed",
        ));
    }
    let conversation = conversation::Entity::find_by_id(segment.conversation_id)
        .one(&tx)
        .await
        .map_err(DbError::from)?
        .ok_or_else(|| DbError::NotFound("Original TODO conversation".into()))?;
    tx.commit().await.map_err(DbError::from)?;
    if let Some(target) = segment.room {
        crate::group_chat::timeline::send_todo_continuation(
            runtime.clone(),
            &target,
            &row.dispatch_id,
            snapshot.prompt,
        )
        .await?;
        return Ok(());
    }
    chat_prompt(
        runtime,
        row,
        conversation,
        segment.agent_type,
        snapshot.prompt,
    )
    .await
}

async fn chat_prompt(
    runtime: &GroupChatRuntime,
    row: &StoredDispatch,
    conversation: conversation::Model,
    agent: AgentType,
    prompt: String,
) -> Result<(), AppCommandError> {
    let db = AppDatabase {
        conn: runtime.conn.clone(),
    };
    let session_id = conversation.external_id;
    let folder = folder::Entity::find_by_id(conversation.folder_id)
        .one(&runtime.conn)
        .await
        .map_err(DbError::from)?
        .filter(|row| row.deleted_at.is_none())
        .ok_or_else(|| DbError::NotFound("Original TODO conversation workspace".into()))?;
    let web_data_dir = runtime.web.then_some(runtime.data_dir.as_path());
    check_web_path(&runtime.conn, web_data_dir, &folder.path).await?;
    if let Some(origin) = &conversation.origin_cwd {
        check_web_path(&runtime.conn, web_data_dir, origin).await?;
    }
    let connection = acp_commands::acp_find_connection_for_conversation_core(
        &runtime.manager,
        &runtime.conn,
        conversation.id,
        session_id.as_deref(),
        agent,
    )
    .await
    .map_err(acp_error)?;
    let id = match connection {
        Some(connection) => connection.connection_id,
        None => {
            let working_dir = conversation.origin_cwd.unwrap_or(folder.path);
            acp_commands::verify_agent_installed(agent)
                .await
                .map_err(acp_error)?;
            let env = acp_commands::build_session_runtime_env(
                &db,
                agent,
                session_id.as_deref(),
                &runtime.data_dir,
            )
            .await
            .map_err(acp_error)?;
            acp_commands::spawn_with_conversation_selection(
                &runtime.manager,
                &db.conn,
                agent,
                Some(working_dir),
                session_id.clone(),
                env,
                "todo-dispatch".into(),
                runtime.emitter.clone(),
                Some(conversation.id),
                None,
                Default::default(),
                &runtime.data_dir,
            )
            .await
            .map_err(acp_error)?
        }
    };
    runtime
        .manager
        .wait_for_session_options(&id, Duration::from_secs(30))
        .await
        .map_err(acp_error)?;
    if let Some(expected_session) = session_id.as_deref() {
        let state = runtime.manager.get_state(&id).await.ok_or_else(|| {
            AppCommandError::new(
                AppErrorCode::SessionBusy,
                "The original conversation is no longer connected",
            )
        })?;
        if !state
            .read()
            .await
            .external_id
            .as_deref()
            .is_some_and(|live| {
                live == expected_session
                    || crate::acp::continued_session_ids(agent, live)
                        .iter()
                        .any(|ancestor| ancestor == expected_session)
            })
        {
            return Err(AppCommandError::new(
                AppErrorCode::GroupChatSessionChanged,
                "The original agent session could not be resumed",
            ));
        }
    }
    if row.channel()? == TodoDispatchChannel::ContinueConversation {
        runtime.manager.send_todo_continuation_prompt(
            &db, &id, (conversation.folder_id, conversation.id), prompt, row.dispatch_id.clone(),
            runtime.web.then(|| runtime.data_dir.clone()),
        ).await.map_err(acp_error)?;
    } else {
        runtime.manager.send_user_prompt(
            &db,
            &id,
            vec![PromptInputBlock::Text { text: prompt }],
            Some(conversation.folder_id),
            Some(conversation.id),
            Some(row.dispatch_id.clone()),
            None,
            None,
            None,
            None,
            &runtime.data_dir,
            runtime.web,
        )
        .await
        // This dispatcher cannot queue extension reroutes. Only an admitted
        // prompt starts a turn and can settle the TODO receipt as sent.
        .and_then(PromptSendOutcome::into_result)
        .map_err(acp_error)?;
    }
    crate::acp::pa_bridge::note_owner_prompt(&id, Some(conversation.id));
    Ok(())
}
