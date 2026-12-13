//! Test fixtures for the ACP runtime. Use real room, event and delegation
//! services, without importing the desktop/server package or starting a listener.

use std::{path::PathBuf, sync::Arc};

use crate::{
    acp::{
        connection::{DbAgentAvailabilityLookup, DelegationInjection},
        delegation::{
            broker::{DbChildStatusLookup, DbDepthLookup, DelegationBroker},
            event_emitter::ConnectionManagerEventEmitter,
            ledger::DelegationLedger,
            listener::{default_socket_path, TokenRegistry},
            live_reply::ConnectionManagerLiveReplyLookup,
            meta_writer::ConnectionManagerMetaWriter,
        },
        manager::{
            ConnectionManager, ConnectionManagerPlanApprovalLookup,
            ConnectionManagerQuestionLookup, ConnectionManagerSpawner,
        },
    },
    db::{AppDatabase, DatabaseOwner},
    group_chat::room_run::{GroupChatRuntime, RoomContext},
    web::event_bridge::{EventEmitter, WebEventBroadcaster},
};

pub(crate) struct AppState {
    pub db: AppDatabase,
    pub connection_manager: ConnectionManager,
    pub emitter: EventEmitter,
    data_dir: PathBuf,
}

impl AppState {
    pub fn new_for_test(db: AppDatabase, data_dir: PathBuf) -> Self {
        let event_broadcaster =
            Arc::new(WebEventBroadcaster::new().with_conversation_database(db.conn.clone()));
        let emitter = EventEmitter::test_web_only(event_broadcaster);
        let connection_manager = ConnectionManager::new();
        let broker =
            build_delegation_stack(&connection_manager, db.conn.clone(), data_dir.clone(), None);
        broker.install_room_event_emitter(emitter.clone());
        Self {
            db,
            connection_manager,
            emitter,
            data_dir,
        }
    }
}

impl From<&AppState> for GroupChatRuntime {
    fn from(state: &AppState) -> Self {
        Self {
            conn: state.db.conn.clone(),
            emitter: state.emitter.clone(),
            manager: state.connection_manager.clone_ref(),
            data_dir: state.data_dir.clone(),
            web: false,
        }
    }
}

impl RoomContext for AppState {
    fn room_runtime(&self) -> GroupChatRuntime {
        self.into()
    }
}

/// Keep the runtime context and the durable ledger on the same connection
/// pool as the test. The upper layer's personal assistant lookup is unused.
pub(crate) fn build_delegation_stack(
    connection_manager: &ConnectionManager,
    conn: sea_orm::DatabaseConnection,
    data_dir: PathBuf,
    owner: Option<&DatabaseOwner>,
) -> Arc<DelegationBroker> {
    connection_manager.install_runtime_context(conn.clone(), data_dir.clone());
    let manager = Arc::new(connection_manager.clone_ref());
    let ledger = DelegationLedger::new(conn.clone(), data_dir.clone());
    let ledger = match owner {
        Some(owner) => ledger.with_database_owner(owner),
        None => ledger,
    };
    let db = Arc::new(AppDatabase { conn });
    let broker = Arc::new(
        DelegationBroker::with_writers(
            Arc::new(ConnectionManagerSpawner {
                manager: manager.clone(),
                db: db.clone(),
                data_dir: Arc::new(data_dir),
            }),
            Arc::new(DbDepthLookup { db: db.clone() }),
            Arc::new(ConnectionManagerMetaWriter {
                manager: manager.clone(),
            }),
            Arc::new(ConnectionManagerEventEmitter {
                manager: manager.clone(),
            }),
        )
        .with_ledger(ledger)
        .with_status_lookup(Arc::new(DbChildStatusLookup { db: db.clone() }))
        .with_live_reply_lookup(Arc::new(ConnectionManagerLiveReplyLookup {
            manager: manager.clone(),
        })),
    );
    connection_manager.install_delegation(DelegationInjection {
        broker: broker.clone(),
        tokens: Arc::new(TokenRegistry::default()),
        socket_path: default_socket_path(&std::env::temp_dir()),
        agent_availability: Arc::new(DbAgentAvailabilityLookup { db }),
        feedback: crate::acp::feedback::FeedbackRuntimeConfig::new(),
        ask: crate::acp::question::QuestionRuntimeConfig::new(),
        sessions: crate::acp::session_info::SessionInfoRuntimeConfig::new(),
        authoring: crate::acp::chat_authoring::ChatAuthoringRuntimeConfig::new(),
        browser: crate::acp::browser_tools::BrowserToolsRuntimeConfig::new(),
        computer: crate::acp::computer_tools::ComputerToolsRuntimeConfig::new(),
        questions: Arc::new(ConnectionManagerQuestionLookup {
            manager: manager.clone(),
        }),
        plan_approvals: Arc::new(ConnectionManagerPlanApprovalLookup { manager }),
    });
    broker
}
