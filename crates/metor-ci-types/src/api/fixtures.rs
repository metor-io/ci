//! Golden wire fixtures as `include_str!` constants, plus the exchange-scenario matcher in
//! [`exchange`]. Behind the `fixtures` feature, for the server's and client's tests.
//!
//! The files live in `tests/fixtures/api/`. They pin the contract: any change to the wire format
//! needs a fixture diff in the same change.

pub mod exchange;

macro_rules! fixtures {
    ($all:ident; $( $dir:ident { $($konst:ident = $file:literal),* $(,)? } )*) => {
        $(
            #[doc = concat!("`tests/fixtures/api/", stringify!($dir), "/`.")]
            pub mod $dir {
                $(
                    #[doc = concat!("`", $file, ".json`")]
                    pub const $konst: &str = include_str!(concat!(
                        "../../tests/fixtures/api/", stringify!($dir), "/", $file, ".json"
                    ));
                )*
            }
        )*
        #[doc = concat!("Every file of `", stringify!($all), "` as `(\"dir/file.json\", contents)`.")]
        pub const $all: &[(&str, &str)] = &[
            $($( (concat!(stringify!($dir), "/", $file, ".json"), $dir::$konst), )*)*
        ];
    };
}

fixtures! { ALL;
    objects {
        JOB_PENDING = "job_pending",
        JOB_RUNNING = "job_running",
        JOB_FAILED_RUNNER_ERROR = "job_failed_runner_error",
        JOB_CANCELLING = "job_cancelling",
        JOB_POPPED = "job_popped",
        JOB_WAITING = "job_waiting",
        JOB_GATE_OPEN = "job_gate_open",
        JOB_GATE_ANSWERED = "job_gate_answered",
        RUNNER = "runner",
        QUEUE = "queue",
        WEBHOOK = "webhook",
        IDENTITY_PROVIDER = "identity_provider",
        ROLE_BINDING = "role_binding",
        ARTIFACT_FILE = "artifact_file",
        ARTIFACT_TEST_REPORT = "artifact_test_report",
        ARTIFACT_ANNOTATION = "artifact_annotation",
        ARTIFACT_ACTION = "artifact_action",
        JOB_FROM_ACTION = "job_from_action",
        SPEC = "spec",
        PROJECT = "project",
    }
    write {
        CREATE_JOB_MIN = "create_job_min",
        CREATE_JOB_FULL = "create_job_full",
        CREATE_RUNNER = "create_runner",
        PUT_JOB_CLAIM_MINIMAL = "put_job_claim_minimal",
        CREATE_JOB_QUEUED = "create_job_queued",
        CREATE_JOB_GATE = "create_job_gate",
        CREATE_QUEUE = "create_queue",
        CREATE_QUEUE_MIN = "create_queue_min",
        ENQUEUED = "enqueued",
        CREATE_WEBHOOK = "create_webhook",
        CREATE_WEBHOOK_MIN = "create_webhook_min",
        SET_SECRET = "set_secret",
        HOOK_RESPONSE_CREATED = "hook_response_created",
        HOOK_RESPONSE_SKIPPED = "hook_response_skipped",
        CREATE_IDENTITY_PROVIDER = "create_identity_provider",
        CREATE_ROLE_BINDING = "create_role_binding",
        CREATE_ARTIFACT_FILE = "create_artifact_file",
        CREATE_ARTIFACT_ACTION = "create_artifact_action",
        RUN_ACTION = "run_action",
        ACTION_RUN = "action_run",
        ANSWER_GATE = "answer_gate",
        GATE_ANSWERED = "gate_answered",
        PREVIEW = "preview",
        UPLOAD_URL = "upload_url",
        DOWNLOAD_LINK = "download_link",
        CREATE_ID_TOKEN = "create_id_token",
        ISSUED_ID_TOKEN = "issued_id_token",
    }
    errors {
        UNAUTHENTICATED = "unauthenticated",
        TOKEN_EXPIRED = "token_expired",
        TOKEN_SCOPE_INVALID = "token_scope_invalid",
        FORBIDDEN = "forbidden",
        BAD_REQUEST = "bad_request",
        IF_MATCH_MISMATCH = "if_match_mismatch",
        FILTER_NOT_WATCHABLE = "filter_not_watchable",
        NOT_FOUND = "not_found",
        VERSION_CONFLICT = "version_conflict",
        ALREADY_EXISTS = "already_exists",
        JOB_NOT_TERMINAL = "job_not_terminal",
        JOB_HAS_DEPENDENTS = "job_has_dependents",
        RUNNER_BUSY = "runner_busy",
        LOG_SEQ_CONFLICT = "log_seq_conflict",
        LOG_SEQ_NOT_INCREASING = "log_seq_not_increasing",
        TASK_TERMINAL = "task_terminal",
        RESYNC_REQUIRED = "resync_required",
        PAYLOAD_TOO_LARGE = "payload_too_large",
        PRECONDITION_REQUIRED = "precondition_required",
        INTERNAL = "internal",
        UNAVAILABLE = "unavailable",
        VALIDATION_TWO_VIOLATIONS = "validation_two_violations",
    }
    list {
        JOBS_PAGE = "jobs_page",
        DELIVERIES_PAGE = "deliveries_page",
        DELIVERY = "delivery",
        SESSIONS_PAGE = "sessions_page",
        LOGIN_ATTEMPTS_PAGE = "login_attempts_page",
        JOB_FAMILY = "job_family",
        ARTIFACTS_PAGE = "artifacts_page",
        ID_TOKENS = "id_tokens",
    }
    watch {
        CAUGHT_UP = "caught_up",
        EVENT_CREATE_RUNNER = "event_create_runner",
        EVENT_UPDATE = "event_update",
        EVENT_DELETE = "event_delete",
        HEARTBEAT = "heartbeat",
        RESYNC_REQUIRED = "resync_required",
        ERROR = "error",
    }
    info {
        SERVER_INFO = "server_info",
        AUTH_PROVIDERS = "auth_providers",
        CALLER_SESSION = "caller_session",
        OPENID_CONFIGURATION = "openid_configuration",
        JWKS = "jwks",
        ID_TOKEN_CLAIMS = "id_token_claims",
    }
    logs {
        APPEND_REQUEST = "append_request",
        APPEND_RESPONSE = "append_response",
        PAGE = "page",
        FRAME_CHUNK = "frame_chunk",
        FRAME_HEARTBEAT = "frame_heartbeat",
        FRAME_EOF = "frame_eof",
        FRAME_ERROR = "frame_error",
    }
}

fixtures! { EXCHANGES;
    exchanges {
        CREATE_GET = "01-create-get",
        CLAIM_RACE = "02-claim-race",
        IMMUTABLE_FIELD = "03-immutable-field",
        ILLEGAL_TASK_TRANSITION = "04-illegal-task-transition",
        RUNNER_ERROR = "05-runner-error",
        ABANDON = "06-abandon",
        DUPLICATE_RUNNER = "07-duplicate-runner",
        TOUCH = "08-touch",
        DELETE_BLOCKED = "09-delete-blocked",
        LOGS = "10-logs",
        PAGING = "11-paging",
        PUT_WITHOUT_VERSION = "12-put-without-version",
        QUEUE = "13-queue",
        ACCESS = "14-access",
    }
}
