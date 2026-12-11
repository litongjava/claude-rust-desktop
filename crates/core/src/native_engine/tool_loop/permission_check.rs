//! The permission decision for one call.
use super::*;

impl ToolLoopExecutor {
    pub(super) fn evaluate_tool_input(
        &self,
        manager: &PermissionManager,
        name: &str,
        input: &Value,
    ) -> crate::permissions::PermissionDecision {
        let context = crate::permissions::PermissionContext {
            mcp_read_only: self.mcp_read_only_tools.contains(name),
            tool_name: name.into(),
            tool_input: input.clone(),
            conversation_id: self.conv_id.clone().unwrap_or_default(),
            user_id: None,
            workspace_path: Some(self.workspace_cwd.clone()),
        };
        self.evaluate_tool_permission(manager, &context)
    }

    pub(super) fn evaluate_tool_permission(
        &self,
        manager: &PermissionManager,
        context: &crate::permissions::PermissionContext,
    ) -> crate::permissions::PermissionDecision {
        manager.evaluate_with_github(context, &|| {
            self.customization().is_ok_and(|settings| {
                settings.can_offer_builtin(
                    "GitHub",
                    self.allowed_tools.as_deref(),
                    self.loaded_tools.contains("GitHub"),
                )
            })
        })
    }

    pub(super) async fn check_permission(
        &self,
        tool_name: &str,
        tool_input: &Value,
        tool_use_id: &str,
    ) -> PermissionResult {
        self.check_permission_with(tool_name, tool_input, tool_use_id)
            .await
    }

    pub(super) async fn check_permission_with(
        &self,
        tool_name: &str,
        tool_input: &Value,
        tool_use_id: &str,
    ) -> PermissionResult {
        self.sync_parent_permission_mode();
        let memory_target = match self.memory_target(tool_name, tool_input) {
            Ok(target) => target,
            Err(error) => return PermissionResult::Denied(error.to_string()),
        };
        if memory_target.is_none() {
            if let Some(reason) = self.sandbox_file_change_denial(tool_name, tool_input) {
                return PermissionResult::Denied(reason);
            }
        }
        // ApplyPatch names many files in one patch. A tool-level decision does
        // not distinguish them, so aggregate the explicit rules for every
        // canonical target (both move endpoints included) before the normal
        // tool check. Deny always refuses; an explicit ask requests this exact
        // call's approval instead of inheriting a mode's automatic edit grant.
        if tool_name == "ApplyPatch" && memory_target.is_none() {
            use crate::tools::apply_patch_tool::PathAuthorization;
            if let Some(authorization) = crate::tools::apply_patch_tool::path_authorization(
                &self.workspace_cwd,
                tool_input,
                self.conv_id.as_deref(),
            ) {
                match authorization {
                    PathAuthorization::Denied { path, reason } => {
                        return PermissionResult::Denied(format!(
                            "'{path}' cannot be changed: {reason}"
                        ));
                    }
                    PathAuthorization::ConfirmationRequired { paths } => {
                        let approved_this_call =
                            self.approved_call.as_ref().is_some_and(|approval| {
                                !approval.pre_tool_hook
                                    && approval.tool == tool_name
                                    && approval.input == *tool_input
                                    && approval.id == tool_use_id
                            });
                        if !approved_this_call {
                            return PermissionResult::RequiresConfirmation(format!(
                                "ApplyPatch requires confirmation before changing these files: {}",
                                paths.join(", ")
                            ));
                        }
                    }
                    PathAuthorization::Allowed => {}
                }
            }
        }
        if tool_name == "Read" && tool_input.get("files").is_some_and(Value::is_array) {
            if let Some(ref pm) = self.permission_manager {
                let conv_id = self.conv_id.clone().unwrap_or_default();
                let workspace_path = Some(self.workspace_cwd.clone());
                let mut confirm_paths = Vec::new();
                for path in crate::tools::read::requested_paths(tool_input) {
                    let context = crate::permissions::PermissionContext {
                        mcp_read_only: false,
                        tool_name: "Read".to_owned(),
                        tool_input: json!({ "file_path": path }),
                        conversation_id: conv_id.clone(),
                        user_id: None,
                        workspace_path: workspace_path.clone(),
                    };
                    match pm.evaluate_permission(&context).result {
                        PermissionResult::Denied(reason) => {
                            return PermissionResult::Denied(format!(
                                "'{path}' cannot be read: {reason}"
                            ));
                        }
                        PermissionResult::RequiresConfirmation(_) => {
                            confirm_paths.push(path.to_owned());
                        }
                        PermissionResult::Granted => {}
                    }
                }
                if !confirm_paths.is_empty() {
                    let approved_this_call =
                        self.approved_call.as_ref().is_some_and(|approval| {
                            !approval.pre_tool_hook
                                && approval.tool == tool_name
                                && approval.input == *tool_input
                                && approval.id == tool_use_id
                        });
                    if !approved_this_call {
                        return PermissionResult::RequiresConfirmation(format!(
                            "Read requires confirmation before reading these files: {}",
                            confirm_paths.join(", ")
                        ));
                    }
                }
            }
        }
        if let Some(approval) = self.approved_call.as_ref().filter(|approval| {
            !(approval.pre_tool_hook && memory_target.is_some())
                && approval.tool == tool_name
                && approval.input == *tool_input
                && approval.id == tool_use_id
        }) {
            return self
                .permission_hard_denial_for(tool_name, tool_input, approval.pre_tool_hook)
                .map(PermissionResult::Denied)
                .unwrap_or(PermissionResult::Granted);
        }
        if let Some(ref pm) = self.permission_manager {
            let conv_id = self.conv_id.clone().unwrap_or_default();
            let workspace_path = Some(self.workspace_cwd.clone());

            let context = crate::permissions::PermissionContext {
                mcp_read_only: self.mcp_read_only_tools.contains(tool_name),
                // A legacy dispatch alias passes the same permission checks as
                // the current tool name it was folded into.
                tool_name: crate::permissions::patterns::canonical_tool_name(tool_name).to_owned(),
                tool_input: memory_target
                    .as_ref()
                    .map(|name| self.memory_permission_input(tool_input, name))
                    .unwrap_or_else(|| tool_input.clone()),
                conversation_id: conv_id,
                user_id: None,
                workspace_path,
            };
            if memory_target.is_some() {
                return pm.check_memory_document_permission(&context);
            }
            if self.is_plan_document_tool(tool_name, tool_input) {
                return pm.check_plan_document_permission(&context);
            }
            let decision = self.evaluate_tool_permission(pm, &context);
            if let Some(url) = crate::permissions::PermissionManager::http_fetch_url(&context) {
                use crate::permissions::DecisionOrigin;
                // Local HTTP gets a single combined review in run_http_fetch. It
                // must honor explicit asks even when the origin has a saved grant.
                if matches!(decision.result, PermissionResult::RequiresConfirmation(_))
                    && crate::permissions::web_fetch::requires_local_approval(url.as_str())
                {
                    return PermissionResult::Granted;
                }
                // DontAsk turns an unresolved prompt into a denial but preserves
                // its origin. Only default/boundary decisions may use a grant.
                if matches!(
                    decision.origin,
                    DecisionOrigin::DefaultPrompt | DecisionOrigin::NetworkBoundary
                ) {
                    match self.http_grant(&url.origin().ascii_serialization()) {
                        Ok(Some(_)) => return PermissionResult::Granted,
                        Ok(None) => {}
                        Err(error) => return PermissionResult::Denied(error.to_string()),
                    }
                }
            }
            if pm.get_mode() == crate::permissions::PermissionMode::Auto {
                if !decision.classifier_eligible {
                    return decision.result;
                }
                let Some(root) = self
                    .search_config_path
                    .as_deref()
                    .and_then(crate::data_layout::data_root_of)
                else {
                    return super::super::auto_permissions::manual_fallback(
                        self.auto_manual_interactive,
                        "Auto classifier requires a configured data directory",
                    );
                };
                let service = match crate::services::session_messages::context(root) {
                    Ok(service) => service,
                    Err(_) => {
                        return super::super::auto_permissions::manual_fallback(
                            self.auto_manual_interactive,
                            "Auto classifier settings unavailable",
                        )
                    }
                };
                let authorization = super::super::auto_permissions::authorize(
                    &service,
                    pm,
                    &context,
                    &self.provider,
                    &self.auto_history,
                    self.auto_manual_interactive,
                )
                .await
                .with_denial_hook(self.hooks.as_deref(), &context, tool_use_id)
                .await;
                if let Some(telemetry) = authorization.telemetry {
                    let _ = self.event_tx.send(EngineEvent::Usage(telemetry)).await;
                }
                authorization.result
            } else {
                decision.result
            }
        } else {
            PermissionResult::Granted
        }
    }
}
