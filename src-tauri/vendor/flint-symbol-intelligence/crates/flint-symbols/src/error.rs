//! Stable error and steer codes for symbol intelligence surfaces.
//!
//! Hosts and model harnesses route on `code` and `steer.kind`; messages are
//! presentation only.

use serde::{Deserialize, Serialize};

/// The required stable error codes from specification Section 21.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SymbolErrorCode {
    #[serde(rename = "symbol_tools_disabled")]
    ToolsDisabled,
    #[serde(rename = "symbol_language_not_selected")]
    LanguageNotSelected,
    #[serde(rename = "symbol_language_not_supported")]
    LanguageNotSupported,
    #[serde(rename = "symbol_component_missing")]
    ComponentMissing,
    #[serde(rename = "symbol_component_install_failed")]
    ComponentInstallFailed,
    #[serde(rename = "symbol_component_drift")]
    ComponentDrift,
    #[serde(rename = "symbol_project_toolchain_required")]
    ProjectToolchainRequired,
    #[serde(rename = "symbol_server_start_failed")]
    ServerStartFailed,
    #[serde(rename = "symbol_server_initialization_failed")]
    ServerInitializationFailed,
    #[serde(rename = "symbol_server_busy")]
    ServerBusy,
    #[serde(rename = "symbol_server_crashed")]
    ServerCrashed,
    #[serde(rename = "symbol_server_unhealthy")]
    ServerUnhealthy,
    #[serde(rename = "symbol_protocol_violation")]
    ProtocolViolation,
    #[serde(rename = "symbol_request_timed_out")]
    RequestTimedOut,
    #[serde(rename = "symbol_request_cancelled")]
    RequestCancelled,
    #[serde(rename = "symbol_operation_unsupported")]
    OperationUnsupported,
    #[serde(rename = "symbol_not_found")]
    NotFound,
    #[serde(rename = "symbol_ambiguous")]
    Ambiguous,
    #[serde(rename = "symbol_address_stale")]
    AddressStale,
    #[serde(rename = "symbol_cursor_invalid")]
    CursorInvalid,
    #[serde(rename = "symbol_cursor_stale")]
    CursorStale,
    #[serde(rename = "symbol_path_outside_project")]
    PathOutsideProject,
    #[serde(rename = "symbol_source_unreadable")]
    SourceUnreadable,
    #[serde(rename = "symbol_position_invalid")]
    PositionInvalid,
    #[serde(rename = "symbol_result_too_large")]
    ResultTooLarge,
    #[serde(rename = "symbol_rename_not_valid")]
    RenameNotValid,
    #[serde(rename = "symbol_rename_plan_too_large")]
    RenamePlanTooLarge,
    #[serde(rename = "symbol_rename_resource_operation_unsupported")]
    RenameResourceOperationUnsupported,
    #[serde(rename = "symbol_rename_conflict")]
    RenameConflict,
    #[serde(rename = "symbol_rename_denied")]
    RenameDenied,
    #[serde(rename = "symbol_rename_commit_failed")]
    RenameCommitFailed,
    #[serde(rename = "symbol_rename_rollback_incomplete")]
    RenameRollbackIncomplete,
    #[serde(rename = "symbol_internal_error")]
    InternalError,
    /// Structural request fault outside the required stable set; hosts route
    /// it like any typed code.
    #[serde(rename = "symbol_request_invalid")]
    RequestInvalid,
}

/// The required stable steer kinds from specification Section 21.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolSteerKind {
    EnableSymbolTools,
    SelectProjectLanguage,
    InstallSymbolComponent,
    RepairSymbolComponent,
    ResolveProjectToolchain,
    RetrySymbolOperation,
    RepeatSymbolDiscovery,
    NarrowSymbolScope,
    ContinueSymbolPage,
    ChooseSymbolCandidate,
    UseTextSearchExplicitly,
    AskOperator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolSteer {
    pub kind: SymbolSteerKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolError {
    pub code: SymbolErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steer: Option<SymbolSteer>,
}

impl SymbolError {
    pub fn new(code: SymbolErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            steer: None,
        }
    }

    pub fn with_steer(mut self, kind: SymbolSteerKind) -> Self {
        self.steer = Some(SymbolSteer { kind });
        self
    }
}

impl std::fmt::Display for SymbolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for SymbolError {}
