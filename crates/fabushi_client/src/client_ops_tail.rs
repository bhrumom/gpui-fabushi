use super::*;

impl TelegramClient {
    pub fn upsert_cloud_computer(
        &self,
        req: &UpsertCloudComputerRequest,
    ) -> Result<ComputerNodeDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.upsert_cloud_computer(&token, req).await })
    }

    pub async fn upsert_cloud_computer_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &UpsertCloudComputerRequest,
    ) -> Result<ComputerNodeDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.upsert_cloud_computer(token, req).await?)
    }

    pub fn upsert_cloud_computer_async<'a>(
        &'a self,
        req: &'a UpsertCloudComputerRequest,
    ) -> impl std::future::Future<Output = Result<ComputerNodeDto>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.upsert_cloud_computer_with_token(&token, expected_epoch, req)
                .await
        }
    }

    pub fn update_computer_policy(
        &self,
        node_id: &str,
        req: &UpdateComputerPolicyRequest,
    ) -> Result<ComputerNodeDto> {
        let (start_epoch, token) = self.snapshot_pinned_session()?;
        let http = self.http_client.clone();
        let updated =
            self.block_on_http(
                async move { http.update_computer_policy(&token, node_id, req).await },
            )?;
        if self.is_same_session_epoch(start_epoch) {
            self.tailnet.sync_node_policy_from_dto(&updated);
        }
        Ok(updated)
    }

    pub async fn update_computer_policy_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        node_id: &str,
        req: &UpdateComputerPolicyRequest,
    ) -> Result<ComputerNodeDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        let updated = self
            .http_client
            .update_computer_policy(token, node_id, req)
            .await?;
        if self.ensure_pinned_session(expected_epoch, token).is_ok() {
            self.tailnet.sync_node_policy_from_dto(&updated);
        }
        Ok(updated)
    }

    pub async fn register_current_host_computer_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<ComputerNodeDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .register_current_host_computer(token)
            .await?)
    }

    pub async fn process_ready_local_computer_commands_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<Vec<PendingComputerCommandDto>> {
        self.ensure_pinned_session(expected_epoch, token)?;
        let pending = self.http_client.poll_local_computer_commands(token).await?;
        self.ensure_pinned_session(expected_epoch, token)?;
        let mut waiting = Vec::new();
        for cmd in pending {
            if cmd.requires_user_approval && !cmd.approved {
                waiting.push(cmd);
                continue;
            }
            self.ensure_pinned_session(expected_epoch, token)?;
            let Some(exec_res) =
                crate::net::api_computers::execute_approved_local_computer_command_once(&cmd).await
            else {
                continue;
            };
            self.ensure_pinned_session(expected_epoch, token)?;
            self.http_client
                .complete_computer_command(token, &cmd.command_id, &exec_res)
                .await?;
        }
        Ok(waiting)
    }

    pub async fn execute_remote_computer_op_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &RemoteComputerCommandRequest,
    ) -> Result<RemoteComputerCommandResult> {
        self.ensure_pinned_session(expected_epoch, token)?;
        if let Some(res) = self.tailnet.execute_peer_op(req).await {
            self.ensure_pinned_session(expected_epoch, token)?;
            return Ok(res);
        }
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .execute_remote_computer_op(token, req)
            .await?)
    }

    pub async fn list_computers_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<ComputerListResponse> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.list_computers(token).await?)
    }

    pub fn delete_computer(&self, node_id: &str) -> Result<()> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.delete_computer(&token, node_id).await })
    }

    pub async fn delete_computer_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        node_id: &str,
    ) -> Result<()> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.delete_computer(token, node_id).await?)
    }

    pub fn delete_computer_async<'a>(
        &'a self,
        node_id: &'a str,
    ) -> impl std::future::Future<Output = Result<()>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.delete_computer_with_token(&token, expected_epoch, node_id)
                .await
        }
    }

    pub fn test_computer_connection(&self, node_id: &str) -> Result<RemoteComputerCommandResult> {
        let (expected_epoch, token) = self.snapshot_pinned_session()?;
        let token_for_check = token.clone();
        let tailnet = Arc::clone(&self.tailnet);
        let http = self.http_client.clone();
        let p2p_req = RemoteComputerCommandRequest {
            node_id: node_id.to_string(),
            caller_device_id: Some(self.device_id()),
            caller_bot_id: None,
            caller_label: format!("Device {}", self.device_id()),
            operation: RemoteComputerOp::TestConnection,
        };
        let node_owned = node_id.to_string();
        let res = self.block_on_http(async move {
            if let Some(p2p_res) = tailnet.execute_peer_op(&p2p_req).await {
                return Ok(p2p_res);
            }
            http.test_computer_connection(&token, &node_owned).await
        })?;
        self.ensure_pinned_session(expected_epoch, &token_for_check)?;
        Ok(res)
    }

    pub async fn test_computer_connection_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        node_id: &str,
    ) -> Result<RemoteComputerCommandResult> {
        self.ensure_pinned_session(expected_epoch, token)?;
        let p2p_req = RemoteComputerCommandRequest {
            node_id: node_id.to_string(),
            caller_device_id: Some(self.device_id()),
            caller_bot_id: None,
            caller_label: format!("Device {}", self.device_id()),
            operation: RemoteComputerOp::TestConnection,
        };
        if let Some(res) = self.tailnet.execute_peer_op(&p2p_req).await {
            self.ensure_pinned_session(expected_epoch, token)?;
            return Ok(res);
        }
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .test_computer_connection(token, node_id)
            .await?)
    }


    /// Executes a remote computer operation synchronously, preferring Tailnet P2P / DERP
    /// before falling back to HTTP `/api/v1/computers/exec` (unified with async path).
    pub fn execute_remote_computer_op(
        &self,
        req: &RemoteComputerCommandRequest,
    ) -> Result<RemoteComputerCommandResult> {
        let (expected_epoch, token) = self.snapshot_pinned_session()?;
        let token_for_check = token.clone();
        let tailnet = Arc::clone(&self.tailnet);
        let http = self.http_client.clone();
        let req_owned = req.clone();
        let res = self.block_on_http(async move {
            if let Some(p2p_res) = tailnet.execute_peer_op(&req_owned).await {
                return Ok(p2p_res);
            }
            http.execute_remote_computer_op(&token, &req_owned).await
        })?;
        self.ensure_pinned_session(expected_epoch, &token_for_check)?;
        Ok(res)
    }

    /// Executes a remote computer operation using a Remote Assist `temp_relay_token` (`fbrelay_*`)
    /// or explicit Bearer token without requiring an account session epoch match.
    pub async fn execute_remote_computer_op_with_assist_token(
        &self,
        assist_relay_token: &str,
        req: &RemoteComputerCommandRequest,
    ) -> Result<RemoteComputerCommandResult> {
        if let Some(res) = self.tailnet.execute_peer_op(req).await {
            return Ok(res);
        }
        Ok(self
            .http_client
            .execute_remote_computer_op(assist_relay_token, req)
            .await?)
    }

    pub fn get_bot_computer_profile(&self, bot_id: u64) -> Result<BotComputerProfileDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.get_bot_computer_profile(&token, bot_id).await })
    }

    pub async fn get_bot_computer_profile_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_id: u64,
    ) -> Result<BotComputerProfileDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .get_bot_computer_profile(token, bot_id)
            .await?)
    }

    pub fn update_bot_computer_profile(
        &self,
        bot_id: u64,
        req: &UpdateBotComputerRequest,
    ) -> Result<BotComputerProfileDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(
            async move { http.update_bot_computer_profile(&token, bot_id, req).await },
        )
    }

    pub async fn update_bot_computer_profile_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        bot_id: u64,
        req: &UpdateBotComputerRequest,
    ) -> Result<BotComputerProfileDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .update_bot_computer_profile(token, bot_id, req)
            .await?)
    }

    pub fn get_remote_assist_info(&self) -> Result<RemoteAssistConfigDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.get_remote_assist_info(&token).await })
    }

    pub async fn get_remote_assist_info_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<RemoteAssistConfigDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.get_remote_assist_info(token).await?)
    }

    pub fn get_remote_assist_info_async(
        &self,
    ) -> impl std::future::Future<Output = Result<RemoteAssistConfigDto>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_remote_assist_info_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn reset_remote_assist_code(&self) -> Result<RemoteAssistConfigDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.reset_remote_assist_code(&token).await })
    }

    pub async fn reset_remote_assist_code_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<RemoteAssistConfigDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.reset_remote_assist_code(token).await?)
    }

    pub fn reset_remote_assist_code_async(
        &self,
    ) -> impl std::future::Future<Output = Result<RemoteAssistConfigDto>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.reset_remote_assist_code_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn set_remote_assist_code(&self, code: &str) -> Result<RemoteAssistConfigDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.set_remote_assist_code(&token, code).await })
    }

    pub async fn set_remote_assist_code_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        code: &str,
    ) -> Result<RemoteAssistConfigDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.set_remote_assist_code(token, code).await?)
    }

    pub fn set_remote_assist_code_async<'a>(
        &'a self,
        code: &'a str,
    ) -> impl std::future::Future<Output = Result<RemoteAssistConfigDto>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.set_remote_assist_code_with_token(&token, expected_epoch, code)
                .await
        }
    }

    pub fn set_remote_assist_allow(&self, allow_assist: bool) -> Result<RemoteAssistConfigDto> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.set_remote_assist_allow(&token, allow_assist).await })
    }

    pub async fn set_remote_assist_allow_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        allow_assist: bool,
    ) -> Result<RemoteAssistConfigDto> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .set_remote_assist_allow(token, allow_assist)
            .await?)
    }

    pub fn set_remote_assist_allow_async(
        &self,
        allow_assist: bool,
    ) -> impl std::future::Future<Output = Result<RemoteAssistConfigDto>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.set_remote_assist_allow_with_token(&token, expected_epoch, allow_assist)
                .await
        }
    }

    pub fn start_remote_assist(&self, req: &AssistStartRequest) -> Result<AssistStartResponse> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.start_remote_assist(&token, req).await })
    }

    pub async fn start_remote_assist_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &AssistStartRequest,
    ) -> Result<AssistStartResponse> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.start_remote_assist(token, req).await?)
    }

    pub fn start_remote_assist_async<'a>(
        &'a self,
        req: &'a AssistStartRequest,
    ) -> impl std::future::Future<Output = Result<AssistStartResponse>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.start_remote_assist_with_token(&token, expected_epoch, req)
                .await
        }
    }

    pub fn list_remote_sessions(&self) -> Result<RemoteSessionsResponse> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.list_remote_sessions(&token).await })
    }

    pub async fn list_remote_sessions_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<RemoteSessionsResponse> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.list_remote_sessions(token).await?)
    }

    pub fn list_remote_sessions_async(
        &self,
    ) -> impl std::future::Future<Output = Result<RemoteSessionsResponse>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.list_remote_sessions_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn disconnect_remote_session(&self, session_id: &str) -> Result<()> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.disconnect_remote_session(&token, session_id).await })
    }

    pub async fn disconnect_remote_session_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        session_id: &str,
    ) -> Result<()> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .disconnect_remote_session(token, session_id)
            .await?)
    }

    pub fn disconnect_remote_session_async<'a>(
        &'a self,
        session_id: &'a str,
    ) -> impl std::future::Future<Output = Result<()>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.disconnect_remote_session_with_token(&token, expected_epoch, session_id)
                .await
        }
    }

    pub fn disconnect_all_remote_sessions(&self) -> Result<serde_json::Value> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.disconnect_all_remote_sessions(&token).await })
    }

    pub async fn disconnect_all_remote_sessions_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<serde_json::Value> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .disconnect_all_remote_sessions(token)
            .await?)
    }

    pub fn disconnect_all_remote_sessions_async(
        &self,
    ) -> impl std::future::Future<Output = Result<serde_json::Value>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.disconnect_all_remote_sessions_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn notify_device_offline(&self, node_id: &str) -> Result<()> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.notify_device_offline(&token, node_id).await })
    }

    pub async fn notify_device_offline_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        node_id: &str,
    ) -> Result<()> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.notify_device_offline(token, node_id).await?)
    }


    pub fn respond_remote_assist(
        &self,
        session_id: &str,
        req: &RemoteAssistRespondRequest,
    ) -> Result<serde_json::Value> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.respond_remote_assist(&token, session_id, req).await })
    }

    pub async fn respond_remote_assist_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        session_id: &str,
        req: &RemoteAssistRespondRequest,
    ) -> Result<serde_json::Value> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .respond_remote_assist(token, session_id, req)
            .await?)
    }


    pub fn report_remote_session_telemetry(
        &self,
        session_id: &str,
        telemetry: &RemoteSessionTelemetryDto,
    ) -> Result<()> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move {
            http.report_remote_session_telemetry(&token, session_id, telemetry)
                .await
        })
    }

    pub async fn report_remote_session_telemetry_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        session_id: &str,
        telemetry: &RemoteSessionTelemetryDto,
    ) -> Result<()> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .report_remote_session_telemetry(token, session_id, telemetry)
            .await?)
    }


    pub fn send_remote_webrtc_signal(
        &self,
        req: &RemoteWebRtcSignalRequest,
    ) -> Result<serde_json::Value> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.send_remote_webrtc_signal(&token, req).await })
    }

    pub async fn send_remote_webrtc_signal_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &RemoteWebRtcSignalRequest,
    ) -> Result<serde_json::Value> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self
            .http_client
            .send_remote_webrtc_signal(token, req)
            .await?)
    }



    pub fn get_webrtc_ice_servers(&self) -> Result<serde_json::Value> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.get_webrtc_ice_servers(&token).await })
    }

    pub async fn get_webrtc_ice_servers_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<serde_json::Value> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.get_webrtc_ice_servers(token).await?)
    }



    pub fn list_remote_audit(&self, limit: Option<usize>) -> Result<RemoteAuditListResponse> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.list_remote_audit(&token, limit).await })
    }

    pub async fn list_remote_audit_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        limit: Option<usize>,
    ) -> Result<RemoteAuditListResponse> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.list_remote_audit(token, limit).await?)
    }


    pub fn fetch_device_thumbnail(&self, node_id: &str) -> Result<Option<String>> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.fetch_device_thumbnail(&token, node_id).await })
    }

    pub async fn fetch_device_thumbnail_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        node_id: &str,
    ) -> Result<Option<String>> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.fetch_device_thumbnail(token, node_id).await?)
    }


    pub fn list_mcp_grants(&self) -> Result<McpOAuthGrantsResponse> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.list_mcp_grants(&token).await })
    }

    pub async fn list_mcp_grants_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> Result<McpOAuthGrantsResponse> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.list_mcp_grants(token).await?)
    }

    pub fn list_mcp_grants_async(
        &self,
    ) -> impl std::future::Future<Output = Result<McpOAuthGrantsResponse>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.list_mcp_grants_with_token(&token, expected_epoch)
                .await
        }
    }

    pub fn revoke_mcp_grant(&self, family_id: &str) -> Result<()> {
        let token = self.require_token()?;
        let http = self.http_client.clone();
        self.block_on_http(async move { http.revoke_mcp_grant(&token, family_id).await })
    }

    pub async fn revoke_mcp_grant_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        family_id: &str,
    ) -> Result<()> {
        self.ensure_pinned_session(expected_epoch, token)?;
        Ok(self.http_client.revoke_mcp_grant(token, family_id).await?)
    }

    pub fn revoke_mcp_grant_async<'a>(
        &'a self,
        family_id: &'a str,
    ) -> impl std::future::Future<Output = Result<()>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.revoke_mcp_grant_with_token(&token, expected_epoch, family_id)
                .await
        }
    }

    pub fn get_user_vault_envelope(
        &self,
    ) -> impl std::future::Future<
        Output = std::result::Result<UserVaultEnvelopeResponse, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_user_vault_envelope_with_token(&token, expected_epoch)
                .await
        }
    }

    pub async fn get_user_vault_envelope_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<UserVaultEnvelopeResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.get_user_vault_envelope(token).await
    }

    pub fn get_user_vault_account_wrap_key(
        &self,
    ) -> impl std::future::Future<
        Output = std::result::Result<
            fabushi_proto::user_vault::AccountWrapKeyResponse,
            HttpClientError,
        >,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_user_vault_account_wrap_key_with_token(&token, expected_epoch)
                .await
        }
    }

    pub async fn get_user_vault_account_wrap_key_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<
        fabushi_proto::user_vault::AccountWrapKeyResponse,
        HttpClientError,
    > {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .get_user_vault_account_wrap_key(token)
            .await
    }

    pub fn put_user_vault_envelope<'a>(
        &'a self,
        envelope: &'a UserVaultKeyEnvelopeDto,
    ) -> impl std::future::Future<
        Output = std::result::Result<UserVaultEnvelopeResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.put_user_vault_envelope_with_token(&token, expected_epoch, envelope)
                .await
        }
    }

    pub async fn put_user_vault_envelope_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        envelope: &UserVaultKeyEnvelopeDto,
    ) -> std::result::Result<UserVaultEnvelopeResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .put_user_vault_envelope(token, envelope)
            .await
    }

    pub fn pull_user_vault_items<'a>(
        &'a self,
        since_revision: Option<i64>,
        category: Option<&'a str>,
    ) -> impl std::future::Future<
        Output = std::result::Result<UserVaultSyncPullResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.pull_user_vault_items_with_token(&token, expected_epoch, since_revision, category)
                .await
        }
    }

    pub async fn pull_user_vault_items_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        since_revision: Option<i64>,
        category: Option<&str>,
    ) -> std::result::Result<UserVaultSyncPullResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .pull_user_vault_items(token, since_revision, category)
            .await
    }

    pub fn put_user_vault_item<'a>(
        &'a self,
        category: &'a str,
        item_key: &'a str,
        req: &'a UpsertUserVaultItemRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<UpsertUserVaultItemResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.put_user_vault_item_with_token(&token, expected_epoch, category, item_key, req)
                .await
        }
    }

    pub async fn put_user_vault_item_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        category: &str,
        item_key: &str,
        req: &UpsertUserVaultItemRequest,
    ) -> std::result::Result<UpsertUserVaultItemResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .put_user_vault_item(token, category, item_key, req)
            .await
    }

    pub fn delete_user_vault_item<'a>(
        &'a self,
        category: &'a str,
        item_key: &'a str,
        expected_revision: Option<i64>,
    ) -> impl std::future::Future<
        Output = std::result::Result<UpsertUserVaultItemResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.delete_user_vault_item_with_token(
                &token,
                expected_epoch,
                category,
                item_key,
                expected_revision,
            )
            .await
        }
    }

    pub async fn delete_user_vault_item_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        category: &str,
        item_key: &str,
        expected_revision: Option<i64>,
    ) -> std::result::Result<UpsertUserVaultItemResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .delete_user_vault_item(token, category, item_key, expected_revision)
            .await
    }

    pub fn archive_local_bot_reply<'a>(
        &'a self,
        chat_id: i64,
        req: &'a ArchiveLocalBotReplyRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<ArchiveLocalBotReplyResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.archive_local_bot_reply_with_token(&token, expected_epoch, chat_id, req)
                .await
        }
    }

    pub async fn archive_local_bot_reply_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: i64,
        req: &ArchiveLocalBotReplyRequest,
    ) -> std::result::Result<ArchiveLocalBotReplyResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .archive_local_bot_reply(token, chat_id, req)
            .await
    }


    pub fn device_sync_request<'a>(
        &'a self,
        req: &'a DeviceSyncRequestBody,
    ) -> impl std::future::Future<
        Output = std::result::Result<DeviceSyncRequestResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.device_sync_request_with_token(&token, expected_epoch, req)
                .await
        }
    }

    pub async fn device_sync_request_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        req: &DeviceSyncRequestBody,
    ) -> std::result::Result<DeviceSyncRequestResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.device_sync_request(token, req).await
    }

    pub fn device_sync_pending(
        &self,
    ) -> impl std::future::Future<
        Output = std::result::Result<PendingDeviceSyncListResponse, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.device_sync_pending_with_token(&token, expected_epoch)
                .await
        }
    }

    pub async fn device_sync_pending_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
    ) -> std::result::Result<PendingDeviceSyncListResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.device_sync_pending(token).await
    }

    pub fn device_sync_approve<'a>(
        &'a self,
        request_id: &'a str,
        req: &'a ApproveDeviceSyncRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<DeviceSyncActionResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.device_sync_approve_with_token(&token, expected_epoch, request_id, req)
                .await
        }
    }

    pub async fn device_sync_approve_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        request_id: &str,
        req: &ApproveDeviceSyncRequest,
    ) -> std::result::Result<DeviceSyncActionResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .device_sync_approve(token, request_id, req)
            .await
    }

    pub fn device_sync_deny<'a>(
        &'a self,
        request_id: &'a str,
    ) -> impl std::future::Future<
        Output = std::result::Result<DeviceSyncActionResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.device_sync_deny_with_token(&token, expected_epoch, request_id)
                .await
        }
    }

    pub async fn device_sync_deny_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        request_id: &str,
    ) -> std::result::Result<DeviceSyncActionResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.device_sync_deny(token, request_id).await
    }

    pub fn device_sync_status<'a>(
        &'a self,
        request_id: &'a str,
    ) -> impl std::future::Future<
        Output = std::result::Result<DeviceSyncStatusResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.device_sync_status_with_token(&token, expected_epoch, request_id)
                .await
        }
    }

    pub async fn device_sync_status_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        request_id: &str,
    ) -> std::result::Result<DeviceSyncStatusResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.device_sync_status(token, request_id).await
    }
}

impl TelegramClient {
    fn is_owned_by_current_user(&self, owner_user_id: i64) -> bool {
        self.current_user_id()
            .map_or(false, |uid| uid as i64 == owner_user_id)
    }

    fn is_not_foreign_creation(&self, owner_user_id: i64) -> bool {
        self.current_user_id()
            .map_or(true, |uid| uid as i64 == owner_user_id)
    }

    fn evict_non_public_catalog_items(&self, items: &[UserCreationDto]) {
        for item in items {
            if item.deleted_at_ms.is_some()
                || !item.has_live_published_version
                || item.visibility != CreationVisibility::Public
            {
                self.local_store
                    .remove_public_catalog_item(&item.creation_id);
            }
        }
    }

    pub async fn create_creation(
        &self,
        req: &CreateCreationRequest,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let created = self.http_client.create_creation(&token, req).await?;
        if self.is_not_foreign_creation(created.owner_user_id) {
            self.local_store.upsert_user_creations(&[created.clone()]);
        }
        Ok(created)
    }

    pub async fn list_my_creations(
        &self,
        kind: Option<CreationKind>,
        status: Option<CreationReviewStatus>,
        q: Option<&str>,
    ) -> std::result::Result<CreationListResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_my_creations(&token, kind, status, q)
            .await?;
        let own_items: Vec<UserCreationDto> = resp
            .items
            .iter()
            .filter(|item| self.is_not_foreign_creation(item.owner_user_id))
            .cloned()
            .collect();
        if !own_items.is_empty() {
            self.local_store.upsert_user_creations(&own_items);
        }
        Ok(resp)
    }

    pub async fn sync_creations(
        &self,
        since_revision: Option<i64>,
    ) -> std::result::Result<CreationSyncResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .sync_creations(&token, since_revision)
            .await?;
        let own_items: Vec<UserCreationDto> = resp
            .items
            .iter()
            .filter(|item| self.is_not_foreign_creation(item.owner_user_id))
            .cloned()
            .collect();
        self.local_store
            .apply_creations_sync_delta(resp.latest_revision, &own_items);
        self.evict_non_public_catalog_items(&resp.items);
        Ok(resp)
    }

    pub async fn get_creation(
        &self,
        creation_id: &str,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let item = self.http_client.get_creation(&token, creation_id).await?;
        if self.is_owned_by_current_user(item.owner_user_id) {
            self.local_store.upsert_user_creations(&[item.clone()]);
        }
        Ok(item)
    }

    pub async fn update_creation(
        &self,
        creation_id: &str,
        req: &UpdateCreationRequest,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let updated = self
            .http_client
            .update_creation(&token, creation_id, req)
            .await?;
        if self.is_not_foreign_creation(updated.owner_user_id) {
            self.local_store.upsert_user_creations(&[updated.clone()]);
        }
        Ok(updated)
    }

    pub async fn delete_creation(
        &self,
        creation_id: &str,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let deleted = self
            .http_client
            .delete_creation(&token, creation_id)
            .await?;
        if self.is_not_foreign_creation(deleted.owner_user_id) {
            self.local_store.upsert_user_creations(&[deleted.clone()]);
        }
        self.local_store
            .remove_public_catalog_item(&deleted.creation_id);
        Ok(deleted)
    }

    pub async fn submit_creation_for_review(
        &self,
        creation_id: &str,
        req: Option<&SubmitReviewRequest>,
    ) -> std::result::Result<SubmitReviewResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .submit_creation_for_review(&token, creation_id, req)
            .await?;
        if self.is_not_foreign_creation(resp.creation.owner_user_id) {
            self.local_store
                .upsert_user_creations(&[resp.creation.clone()]);
        }
        Ok(resp)
    }

    pub async fn withdraw_creation_review(
        &self,
        creation_id: &str,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let updated = self
            .http_client
            .withdraw_creation_review(&token, creation_id)
            .await?;
        if self.is_not_foreign_creation(updated.owner_user_id) {
            self.local_store.upsert_user_creations(&[updated.clone()]);
        }
        Ok(updated)
    }

    pub async fn unpublish_creation(
        &self,
        creation_id: &str,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let updated = self
            .http_client
            .unpublish_creation(&token, creation_id)
            .await?;
        if self.is_owned_by_current_user(updated.owner_user_id) {
            self.local_store.upsert_user_creations(&[updated.clone()]);
        }
        self.local_store
            .remove_public_catalog_item(&updated.creation_id);
        Ok(updated)
    }

    pub async fn get_creation_audit(
        &self,
        creation_id: &str,
    ) -> std::result::Result<CreationAuditListResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .get_creation_audit(&token, creation_id)
            .await
    }

    pub async fn list_review_queue(
        &self,
        status: Option<CreationReviewStatus>,
        kind: Option<CreationKind>,
    ) -> std::result::Result<CreationListResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .list_review_queue(&token, status, kind)
            .await
    }

    pub async fn submit_review_decision(
        &self,
        creation_id: &str,
        req: &ReviewDecisionRequest,
    ) -> std::result::Result<UserCreationDto, HttpClientError> {
        let token = self.require_token()?;
        let decided = self
            .http_client
            .submit_review_decision(&token, creation_id, req)
            .await?;
        if self.is_owned_by_current_user(decided.owner_user_id) {
            self.local_store.upsert_user_creations(&[decided.clone()]);
        }
        if decided.deleted_at_ms.is_some()
            || !decided.has_live_published_version
            || decided.visibility != CreationVisibility::Public
        {
            self.local_store
                .remove_public_catalog_item(&decided.creation_id);
        }
        Ok(decided)
    }

    pub async fn search_public_catalog(
        &self,
        kind: Option<CreationKind>,
        q: Option<&str>,
        genre: Option<&str>,
        sort: Option<CatalogSortMode>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<CatalogQueryResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .search_public_catalog(&token, kind, q, genre, sort, limit, offset)
            .await?;
        if !resp.items.is_empty() {
            self.local_store.upsert_public_catalog_items(&resp.items);
        }
        Ok(resp)
    }

    pub async fn list_catalog_books(
        &self,
        q: Option<&str>,
        genre: Option<&str>,
        sort: Option<CatalogSortMode>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<CatalogQueryResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_catalog_books(&token, q, genre, sort, limit, offset)
            .await?;
        if !resp.items.is_empty() {
            self.local_store.upsert_public_catalog_items(&resp.items);
        }
        Ok(resp)
    }

    pub async fn list_catalog_music(
        &self,
        q: Option<&str>,
        genre: Option<&str>,
        sort: Option<CatalogSortMode>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<CatalogQueryResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_catalog_music(&token, q, genre, sort, limit, offset)
            .await?;
        if !resp.items.is_empty() {
            self.local_store.upsert_public_catalog_items(&resp.items);
        }
        Ok(resp)
    }

    pub async fn list_catalog_games(
        &self,
        q: Option<&str>,
        genre: Option<&str>,
        sort: Option<CatalogSortMode>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<CatalogQueryResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_catalog_games(&token, q, genre, sort, limit, offset)
            .await?;
        if !resp.items.is_empty() {
            self.local_store.upsert_public_catalog_items(&resp.items);
        }
        Ok(resp)
    }

    pub async fn list_catalog_appstore(
        &self,
        q: Option<&str>,
        genre: Option<&str>,
        sort: Option<CatalogSortMode>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<AppStoreCatalogResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_catalog_appstore(&token, q, genre, sort, limit, offset)
            .await?;
        let mut combined =
            Vec::with_capacity(resp.featured.len() + resp.apps.len() + resp.cross_vertical.len());
        combined.extend(resp.featured.iter().cloned());
        combined.extend(resp.apps.iter().cloned());
        combined.extend(resp.cross_vertical.iter().cloned());
        if !combined.is_empty() {
            self.local_store.upsert_public_catalog_items(&combined);
        }
        Ok(resp)
    }

    pub async fn recommend_public_catalog(
        &self,
        q: Option<&str>,
        kind: Option<CreationKind>,
        genre: Option<&str>,
        limit: Option<usize>,
    ) -> std::result::Result<CatalogRecommendResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .recommend_public_catalog(&token, q, kind, genre, limit)
            .await
    }

    pub async fn upsert_creation_state(
        &self,
        creation_id: &str,
        req: &UpsertCreationStateRequest,
    ) -> std::result::Result<UserCreationStateDto, HttpClientError> {
        let token = self.require_token()?;
        let saved = self
            .http_client
            .upsert_creation_state(&token, creation_id, req)
            .await?;
        self.local_store.upsert_user_creation_state(saved.clone());
        Ok(saved)
    }

    pub async fn list_my_creation_states(
        &self,
        kind: Option<CreationKind>,
    ) -> std::result::Result<UserCreationStatesResponse, HttpClientError> {
        let token = self.require_token()?;
        let resp = self
            .http_client
            .list_my_creation_states(&token, kind)
            .await?;
        if !resp.items.is_empty() {
            self.local_store.upsert_user_creation_states(&resp.items);
        }
        Ok(resp)
    }

    pub async fn submit_creation_review(
        &self,
        creation_id: &str,
        req: &CreateCreationReviewRequest,
    ) -> std::result::Result<CreationReviewEntryDto, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .submit_creation_review(&token, creation_id, req)
            .await
    }

    pub async fn list_creation_reviews(
        &self,
        creation_id: &str,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<CreationReviewsResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .list_creation_reviews(&token, creation_id, limit, offset)
            .await
    }

    pub async fn submit_game_score(
        &self,
        creation_id: &str,
        req: &SubmitGameScoreRequest,
    ) -> std::result::Result<GameLeaderboardEntryDto, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .submit_game_score(&token, creation_id, req)
            .await
    }

    pub async fn get_game_leaderboard(
        &self,
        creation_id: &str,
        limit: Option<usize>,
    ) -> std::result::Result<GameLeaderboardResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .get_game_leaderboard(&token, creation_id, limit)
            .await
    }

    pub async fn query_bot_inline(
        &self,
        bot_username: &str,
        query: &str,
        kind: Option<CreationKind>,
        limit: Option<usize>,
    ) -> std::result::Result<BotInlineQueryResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .query_bot_inline(&token, bot_username, query, kind, limit)
            .await
    }

    pub fn load_cached_my_creations(
        &self,
        kind: Option<CreationKind>,
        status: Option<CreationReviewStatus>,
    ) -> Vec<UserCreationDto> {
        self.local_store.load_user_creations(kind, status)
    }

    pub async fn sync_my_creations_with_cache(
        &self,
    ) -> std::result::Result<Vec<UserCreationDto>, HttpClientError> {
        let token = self.require_token()?;
        let since = self.local_store.creations_last_revision().max(0);
        match self.http_client.sync_creations(&token, Some(since)).await {
            Ok(delta) => {
                let own_items: Vec<UserCreationDto> = delta
                    .items
                    .iter()
                    .filter(|item| self.is_not_foreign_creation(item.owner_user_id))
                    .cloned()
                    .collect();
                self.local_store
                    .apply_creations_sync_delta(delta.latest_revision, &own_items);
                self.evict_non_public_catalog_items(&delta.items);
                Ok(self.local_store.load_user_creations(None, None))
            }
            Err(HttpClientError::Network(_)) | Err(HttpClientError::Proxy(_)) => {
                Ok(self.local_store.load_user_creations(None, None))
            }
            Err(other) => Err(other),
        }
    }

    pub fn load_cached_my_creation_states(&self) -> Vec<UserCreationStateDto> {
        self.local_store.load_user_creation_states()
    }

    pub async fn sync_my_creation_states_with_cache(
        &self,
        kind: Option<CreationKind>,
    ) -> std::result::Result<Vec<UserCreationStateDto>, HttpClientError> {
        let token = self.require_token()?;
        match self.http_client.list_my_creation_states(&token, kind).await {
            Ok(resp) => {
                if !resp.items.is_empty() {
                    self.local_store.upsert_user_creation_states(&resp.items);
                }
                Ok(resp.items)
            }
            Err(HttpClientError::Network(_)) | Err(HttpClientError::Proxy(_)) => {
                let mut cached = self.local_store.load_user_creation_states();
                if let Some(k) = kind {
                    cached.retain(|s| s.kind == k);
                }
                Ok(cached)
            }
            Err(other) => Err(other),
        }
    }

    pub fn load_cached_public_catalog(
        &self,
        kind: Option<CreationKind>,
    ) -> Vec<PublicCatalogItemDto> {
        self.local_store.load_public_catalog_items(kind)
    }

    pub async fn sync_public_catalog_with_cache(
        &self,
        kind: Option<CreationKind>,
        q: Option<&str>,
        genre: Option<&str>,
        sort: Option<CatalogSortMode>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> std::result::Result<Vec<PublicCatalogItemDto>, HttpClientError> {
        let token = self.require_token()?;
        match self
            .http_client
            .search_public_catalog(&token, kind, q, genre, sort, limit, offset)
            .await
        {
            Ok(resp) => {
                if !resp.items.is_empty() {
                    self.local_store.upsert_public_catalog_items(&resp.items);
                }
                Ok(resp.items)
            }
            Err(HttpClientError::Network(_)) | Err(HttpClientError::Proxy(_)) => {
                let mut cached = self.local_store.load_public_catalog_items(kind);
                if let Some(q_norm) = q
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_lowercase)
                {
                    cached.retain(|item| {
                        item.title.to_lowercase().contains(&q_norm)
                            || item.subtitle.to_lowercase().contains(&q_norm)
                            || item.summary.to_lowercase().contains(&q_norm)
                            || item.author_display_name.to_lowercase().contains(&q_norm)
                            || item
                                .genres
                                .iter()
                                .any(|g| g.to_lowercase().contains(&q_norm))
                            || item.tags.iter().any(|t| t.to_lowercase().contains(&q_norm))
                    });
                }
                if let Some(g_norm) = genre
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_lowercase)
                {
                    cached.retain(|item| {
                        item.genres
                            .iter()
                            .any(|g| g.trim().to_lowercase() == g_norm)
                    });
                }
                if let Some(mode) = sort {
                    match mode {
                        CatalogSortMode::Featured => {
                            cached.sort_by(|a, b| {
                                a.featured_rank
                                    .unwrap_or(u32::MAX)
                                    .cmp(&b.featured_rank.unwrap_or(u32::MAX))
                                    .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
                                    .then_with(|| a.creation_id.cmp(&b.creation_id))
                            });
                        }
                        CatalogSortMode::Popular => {
                            cached.sort_by(|a, b| {
                                b.engagement_count
                                    .cmp(&a.engagement_count)
                                    .then_with(|| {
                                        b.save_or_install_count.cmp(&a.save_or_install_count)
                                    })
                                    .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
                                    .then_with(|| a.creation_id.cmp(&b.creation_id))
                            });
                        }
                        CatalogSortMode::TopRated => {
                            cached.sort_by(|a, b| {
                                b.rating_avg
                                    .total_cmp(&a.rating_avg)
                                    .then_with(|| b.rating_count.cmp(&a.rating_count))
                                    .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
                                    .then_with(|| a.creation_id.cmp(&b.creation_id))
                            });
                        }
                        CatalogSortMode::Newest => {
                            cached.sort_by(|a, b| {
                                b.published_at_ms
                                    .cmp(&a.published_at_ms)
                                    .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                                    .then_with(|| a.creation_id.cmp(&b.creation_id))
                            });
                        }
                    }
                }
                let start = offset.unwrap_or(0);
                let sliced: Vec<PublicCatalogItemDto> = if let Some(lim) = limit {
                    cached.into_iter().skip(start).take(lim).collect()
                } else {
                    cached.into_iter().skip(start).collect()
                };
                Ok(sliced)
            }
            Err(other) => Err(other),
        }
    }

    /// Fetches cloud repository metadata for `app_id` via `GET /api/v1/fabushi/apps/{app_id}/repo`.
    pub async fn get_fapp_repo(
        &self,
        app_id: &str,
    ) -> Result<fabushi_proto::miniapp_repo_contracts::MiniAppRepoInfoDto> {
        let tok = self.token();
        Ok(self.http_client.get_fapp_repo(tok.as_deref(), app_id).await?)
    }

    /// Lists cloud repository revisions via `GET /api/v1/fabushi/apps/{app_id}/repo/revisions`.
    pub async fn list_fapp_repo_revisions(
        &self,
        app_id: &str,
    ) -> Result<fabushi_proto::miniapp_repo_contracts::MiniAppRevisionsResponse> {
        let tok = self.token();
        Ok(self
            .http_client
            .list_fapp_repo_revisions(tok.as_deref(), app_id)
            .await?)
    }

    /// Fetches cloud repository file tree and contents via `GET /api/v1/fabushi/apps/{app_id}/repo/tree`.
    pub async fn get_fapp_repo_tree(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<fabushi_proto::miniapp_repo_contracts::MiniAppTreeResponse> {
        let tok = self.token();
        Ok(self
            .http_client
            .get_fapp_repo_tree(tok.as_deref(), app_id, rev_id)
            .await?)
    }

    /// Computes cloud repository diff between revisions via `GET /api/v1/fabushi/apps/{app_id}/repo/diff`.
    pub async fn get_fapp_repo_diff(
        &self,
        app_id: &str,
        from_rev_id: Option<&str>,
        to_rev_id: Option<&str>,
    ) -> Result<fabushi_proto::miniapp_repo_contracts::MiniAppDiffResponse> {
        let tok = self.token();
        Ok(self
            .http_client
            .get_fapp_repo_diff(tok.as_deref(), app_id, from_rev_id, to_rev_id)
            .await?)
    }

    /// Commits file upserts/deletes via `POST /api/v1/fabushi/apps/{app_id}/repo/commits`.
    pub async fn commit_fapp_repo(
        &self,
        app_id: &str,
        req: &fabushi_proto::miniapp_repo_contracts::MiniAppCommitRequest,
    ) -> Result<fabushi_proto::miniapp_repo_contracts::MiniAppCommitResponse> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .commit_fapp_repo(&token, app_id, req)
            .await?)
    }

    /// Non-destructively reverts a cloud repository via `POST /api/v1/fabushi/apps/{app_id}/repo/revert`.
    pub async fn revert_fapp_repo(
        &self,
        app_id: &str,
        req: &fabushi_proto::miniapp_repo_contracts::MiniAppRevertRequest,
    ) -> Result<fabushi_proto::miniapp_repo_contracts::MiniAppCommitResponse> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .revert_fapp_repo(&token, app_id, req)
            .await?)
    }

    /// Bumps SemVer version & release notes via `POST /api/v1/fabushi/apps/{app_id}/repo/bump-version`.
    pub async fn bump_fapp_repo_version(
        &self,
        app_id: &str,
        req: &fabushi_proto::miniapp_repo_contracts::MiniAppBumpVersionRequest,
    ) -> Result<fabushi_proto::miniapp_repo_contracts::MiniAppBumpVersionResponse> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .bump_fapp_repo_version(&token, app_id, req)
            .await?)
    }

    /// Runs server-side Stage-1 preflight & upgrade diff via `POST /api/v1/fabushi/apps/{app_id}/repo/preflight`.
    pub async fn preflight_fapp_repo(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<fabushi_proto::miniapp_repo_contracts::MiniAppRepoPreflightResponse> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .preflight_fapp_repo(&token, app_id, rev_id)
            .await?)
    }

    /// Downloads an on-the-fly `localDev` `.fapp` preview archive via
    /// `GET /api/v1/fabushi/apps/{app_id}/repo/preview.fapp`.
    pub async fn download_fapp_repo_preview(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<Vec<u8>> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .download_fapp_repo_preview(&token, app_id, rev_id)
            .await?)
    }

    /// Updates `stable` or `beta` channel pointer (or performs instant rollback) via
    /// `PUT /api/v1/fabushi/apps/{app_id}/channels`.
    pub async fn update_fapp_channel(
        &self,
        app_id: &str,
        req: &fabushi_proto::miniapp_repo_contracts::MiniAppChannelUpdateRequest,
    ) -> Result<fabushi_proto::miniapp_repo_contracts::MiniAppChannelUpdateResponse> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .update_fapp_channel(&token, app_id, req)
            .await?)
    }

    /// Links GitHub repository URL and/or `allowRemix` setting via
    /// `PUT /api/v1/fabushi/apps/{app_id}/repo/github`.
    pub async fn update_fapp_github_settings(
        &self,
        app_id: &str,
        req: &fabushi_proto::miniapp_repo_contracts::MiniAppGitHubLinkRequest,
    ) -> Result<fabushi_proto::miniapp_repo_contracts::MiniAppRepoInfoDto> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .update_fapp_github_settings(&token, app_id, req)
            .await?)
    }

    /// Forks/remixes a store MiniApp via `POST /api/v1/fabushi/apps/{app_id}/fork`.
    pub async fn fork_fapp_app(
        &self,
        app_id: &str,
        req: &fabushi_proto::miniapp_repo_contracts::MiniAppForkRequest,
    ) -> Result<fabushi_proto::miniapp_repo_contracts::MiniAppForkResponse> {
        let token = self.require_token()?;
        Ok(self.http_client.fork_fapp_app(&token, app_id, req).await?)
    }

    /// Client-side E2EE backups a developer Ed25519 signing key record into `UserVault`
    /// (`developer_keys/fabushi_miniapp_ed25519_v1`).
    pub async fn backup_developer_signing_key_to_vault(
        &self,
        user_id: u64,
        vault_root_key: &[u8; 32],
        payload: &fabushi_proto::miniapp_repo_contracts::DeveloperKeyVaultPayloadDto,
    ) -> Result<UpsertUserVaultItemResponse> {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .backup_developer_signing_key_to_vault(&token, user_id, vault_root_key, payload)
            .await?)
    }

    /// Pulls and E2EE-decrypts the developer Ed25519 signing key record from `UserVault`
    /// (`developer_keys/fabushi_miniapp_ed25519_v1`).
    pub async fn restore_developer_signing_key_from_vault(
        &self,
        user_id: u64,
        vault_root_key: &[u8; 32],
    ) -> Result<Option<fabushi_proto::miniapp_repo_contracts::DeveloperKeyVaultPayloadDto>>
    {
        let token = self.require_token()?;
        Ok(self
            .http_client
            .restore_developer_signing_key_from_vault(&token, user_id, vault_root_key)
            .await?)
    }
}
