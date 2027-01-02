use super::*;

impl HttpClient {
    /// Dispatches an email verification challenge code via POST /api/v1/auth/email/send-code.
    pub async fn email_send_code(
        &self,
        email: &str,
    ) -> Result<EmailSendCodeResponse, HttpClientError> {
        self.ensure_request_egress_allowed(&reqwest::Method::POST, "/api/v1/auth/email/send-code").await?;
        let client = self.client.clone();
        let url = format!("{}/api/v1/auth/email/send-code", self.base_url);
        let req_body = EmailSendCodeRequest {
            email: email.to_string(),
        };
        self.run_on_tokio(async move {
            let resp = client.post(&url).json(&req_body).send().await?;
            let status = resp.status();
            if status.is_success() {
                let data = resp.json::<EmailSendCodeResponse>().await?;
                Ok(data)
            } else if status == StatusCode::CONFLICT {
                let msg = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Conflict(msg))
            } else {
                let body = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: body,
                })
            }
        })
        .await
    }

    /// Convenience wrapper for email_send_code taking EmailSendCodeRequest.
    pub async fn send_email_code(
        &self,
        req: &EmailSendCodeRequest,
    ) -> Result<EmailSendCodeResponse, HttpClientError> {
        self.email_send_code(&req.email).await
    }

    /// Completes email registration and returns session token via POST /api/v1/auth/email/register.
    pub async fn email_register(
        &self,
        req: &EmailRegisterRequest,
    ) -> Result<AuthResponse, HttpClientError> {
        self.ensure_request_egress_allowed(&reqwest::Method::POST, "/api/v1/auth/email/register").await?;
        let client = self.client.clone();
        let url = format!("{}/api/v1/auth/email/register", self.base_url);
        let req_owned = req.clone();
        self.run_on_tokio(async move {
            let resp = client.post(&url).json(&req_owned).send().await?;
            let status = resp.status();
            if status == StatusCode::CREATED || status == StatusCode::OK {
                let data = resp.json::<AuthResponse>().await?;
                Ok(data)
            } else if status == StatusCode::CONFLICT {
                let msg = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Conflict(msg))
            } else {
                let body = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: body,
                })
            }
        })
        .await
    }

    /// Validates current session token and retrieves user profile via GET /api/v1/auth/me.
    pub async fn get_me(&self, token: &str) -> Result<UserMeResponse, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/auth/me", self.base_url);
        let token_owned = token.to_string();
        self.run_on_tokio(async move {
            let resp = client.get(&url).bearer_auth(&token_owned).send().await?;
            let status = resp.status();
            if status == StatusCode::OK {
                let data = resp.json::<UserMeResponse>().await?;
                Ok(data)
            } else if status == StatusCode::UNAUTHORIZED {
                let msg = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Unauthorized(msg))
            } else {
                let body = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: body,
                })
            }
        })
        .await
    }

    /// Dispatches an AI Bot execution request via POST /api/v1/agent/runs.
    pub async fn agent_runs(
        &self,
        token: &str,
        req: &AgentRunRequest,
    ) -> Result<AgentRunResponse, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/agent/runs", self.base_url);
        let token_owned = token.to_string();
        let req_owned = req.clone();
        self.run_on_tokio(async move {
            let resp = client
                .post(&url)
                .bearer_auth(&token_owned)
                .json(&req_owned)
                .send()
                .await?;
            let status = resp.status();
            if status == StatusCode::OK {
                let data = resp.json::<AgentRunResponse>().await?;
                Ok(data)
            } else if status == StatusCode::UNAUTHORIZED {
                let msg = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Unauthorized(msg))
            } else {
                let body = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: body,
                })
            }
        })
        .await
    }

    /// Revokes an active session via DELETE /api/v1/auth/sessions/{session_id}.
    pub async fn revoke_session(
        &self,
        token: &str,
        session_id: &str,
    ) -> Result<bool, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/auth/sessions/{}", self.base_url, session_id);
        let token_owned = token.to_string();
        self.run_on_tokio(async move {
            let resp = client.delete(&url).bearer_auth(&token_owned).send().await?;
            if resp.status().is_success() {
                Ok(true)
            } else if resp.status() == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: resp.status().as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Sends a message via POST /api/v1/messages/send
    pub async fn send_message(
        &self,
        token: &str,
        req: &SendMessageHttpRequest,
    ) -> Result<SendMessageHttpResponse, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/messages/send", self.base_url);
        let token_owned = token.to_string();
        let req_owned = req.clone();

        self.run_on_tokio(async move {
            let resp = client
                .post(&url)
                .bearer_auth(&token_owned)
                .json(&req_owned)
                .send()
                .await?;
            let status = resp.status();
            if status == StatusCode::OK || status == StatusCode::CREATED {
                let data = resp.json::<SendMessageHttpResponse>().await?;
                Ok(data)
            } else if status == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Fetches the user's active chats via GET /api/v1/chats
    pub async fn get_chats(&self, token: &str) -> Result<Vec<ChatSummary>, HttpClientError> {
        let (chats, _) = self.get_chats_with_rich(token).await?;
        Ok(chats)
    }

    /// Fetches GET /api/v1/chats once and parses both the summary list and rich chat DTOs.
    pub async fn get_chats_with_rich(
        &self,
        token: &str,
    ) -> Result<
        (
            Vec<ChatSummary>,
            Option<Vec<crate::net::hermes_client::HermesRichChatDto>>,
        ),
        HttpClientError,
    > {
        let url = format!("{}/api/v1/chats", self.base_url);
        let text = self.get_authorized_text(token, &url).await?;
        let summaries = {
            #[derive(Debug, Deserialize)]
            struct WireChatSummary {
                chat_id: u64,
                title: String,
                #[serde(default)]
                chat_type: u8,
                #[serde(default)]
                unread_count: u32,
                #[serde(default)]
                last_message: Option<String>,
                #[serde(default)]
                is_group: Option<bool>,
                #[serde(default)]
                is_bot: Option<bool>,
                #[serde(default)]
                avatar_color: Option<u32>,
                #[serde(default, deserialize_with = "deserialize_flexible_date")]
                updated_at: Option<i64>,
                #[serde(default)]
                peer_display_name: Option<String>,
            }
            #[derive(Debug, Deserialize)]
            #[serde(untagged)]
            enum WireChatsListResponse {
                Wrapped { chats: Vec<WireChatSummary> },
                List(Vec<WireChatSummary>),
            }
            let data = serde_json::from_str::<WireChatsListResponse>(&text)?;
            let raw = match data {
                WireChatsListResponse::Wrapped { chats } => chats,
                WireChatsListResponse::List(chats) => chats,
            };
            raw.into_iter()
                .map(|row| {
                    let is_bot_direct = (row.is_bot.unwrap_or(false) || row.chat_type == 4)
                        && !row.is_group.unwrap_or(false)
                        && !matches!(row.chat_type, 1 | 2 | 3 | 5);
                    let title = if is_bot_direct {
                        if let Some(peer_name) = row
                            .peer_display_name
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            let is_default_welcome = (700_000_000..750_000_000).contains(&row.chat_id)
                                && row.title == "Telegram Official Bot"
                                && peer_name == "Fabushi AI";
                            if is_default_welcome {
                                row.title
                            } else {
                                peer_name.to_string()
                            }
                        } else {
                            row.title
                        }
                    } else {
                        row.title
                    };
                    ChatSummary {
                        chat_id: row.chat_id,
                        title,
                        chat_type: row.chat_type,
                        unread_count: row.unread_count,
                        last_message: row.last_message,
                        is_group: row.is_group,
                        is_bot: row.is_bot,
                        avatar_color: row.avatar_color,
                        updated_at: row.updated_at,
                    }
                })
                .collect()
        };
        let rich = crate::net::http_helpers::decode_vec_or_field(
            StatusCode::OK,
            text,
            &["chats"],
        )
        .ok();
        Ok((summaries, rich))
    }

    /// Fetches chat message history, trying GET /api/v1/chats/:id/messages
    /// with graceful fallback to GET /api/v1/messages/history?chat_id=:id
    pub async fn get_chat_messages(
        &self,
        token: &str,
        chat_id: u64,
        limit: Option<usize>,
    ) -> Result<Vec<HistoricalMessage>, HttpClientError> {
        self.get_chat_messages_in_topic(token, chat_id, limit, None)
            .await
    }

    /// Fetches chat message history optionally scoped to a forum `topic_id` (`?topic_id=`).
    pub async fn get_chat_messages_in_topic(
        &self,
        token: &str,
        chat_id: u64,
        limit: Option<usize>,
        topic_id: Option<i64>,
    ) -> Result<Vec<HistoricalMessage>, HttpClientError> {
        let client = self.client.clone();
        let primary_url = format!("{}/api/v1/chats/{}/messages", self.base_url, chat_id);
        let fallback_url = format!(
            "{}/api/v1/messages/history?chat_id={}",
            self.base_url, chat_id
        );
        let token_owned = token.to_string();
        let valid_topic_id = topic_id.filter(|&tid| tid > 0);

        self.run_on_tokio(async move {
            let build_get = |url: &str| {
                let mut req = client.get(url).bearer_auth(&token_owned);
                if let Some(l) = limit {
                    req = req.query(&[("limit", l.to_string())]);
                }
                if let Some(tid) = valid_topic_id {
                    req = req.query(&[("topic_id", tid.to_string())]);
                }
                req
            };

            // 1. Try primary REST path
            let resp = build_get(&primary_url).send().await;

            match resp {
                Ok(r) if r.status() == StatusCode::OK => {
                    let data = r.json::<MessagesHistoryResponse>().await?;
                    return Ok(data.into_messages());
                }
                Ok(r) if r.status() == StatusCode::UNAUTHORIZED => {
                    return Err(HttpClientError::Unauthorized(
                        r.text().await.unwrap_or_default(),
                    ));
                }
                _ => {} // 404 or connection error on primary -> fall through to fallback
            }

            // 2. Fallback to /api/v1/messages/history query
            let resp2 = build_get(&fallback_url).send().await?;
            let status2 = resp2.status();
            if status2 == StatusCode::OK {
                let data = resp2.json::<MessagesHistoryResponse>().await?;
                Ok(data.into_messages())
            } else if status2 == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp2.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status2.as_u16(),
                    message: resp2.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Fetches chat history once and parses both historical messages and rich metadata.
    pub async fn get_chat_messages_in_topic_with_rich(
        &self,
        token: &str,
        chat_id: u64,
        limit: Option<usize>,
        topic_id: Option<i64>,
    ) -> Result<
        (
            Vec<HistoricalMessage>,
            Option<Vec<crate::net::hermes_client::HermesRichMessageDto>>,
        ),
        HttpClientError,
    > {
        let client = self.client.clone();
        let primary_url = format!("{}/api/v1/chats/{}/messages", self.base_url, chat_id);
        let fallback_url = format!(
            "{}/api/v1/messages/history?chat_id={}",
            self.base_url, chat_id
        );
        let token_owned = token.to_string();
        let valid_topic_id = topic_id.filter(|&tid| tid > 0);

        self.run_on_tokio(async move {
            let build_get = |url: &str| {
                let mut req = client.get(url).bearer_auth(&token_owned);
                if let Some(l) = limit {
                    req = req.query(&[("limit", l.to_string())]);
                }
                if let Some(tid) = valid_topic_id {
                    req = req.query(&[("topic_id", tid.to_string())]);
                }
                req
            };

            let parse_body = |text: String| {
                let data = serde_json::from_str::<MessagesHistoryResponse>(&text)?;
                let messages = data.into_messages();
                let rich = crate::net::http_helpers::decode_vec_or_field(
                    StatusCode::OK,
                    text,
                    &["messages"],
                )
                .ok();
                Ok((messages, rich))
            };

            let resp = build_get(&primary_url).send().await;
            match resp {
                Ok(r) if r.status() == StatusCode::OK => {
                    let text = r.text().await?;
                    return parse_body(text);
                }
                Ok(r) if r.status() == StatusCode::UNAUTHORIZED => {
                    return Err(HttpClientError::Unauthorized(
                        r.text().await.unwrap_or_default(),
                    ));
                }
                _ => {}
            }

            let resp2 = build_get(&fallback_url).send().await?;
            let status2 = resp2.status();
            let text2 = resp2.text().await?;
            if status2 == StatusCode::OK {
                parse_body(text2)
            } else if status2 == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(text2))
            } else {
                Err(HttpClientError::Api {
                    status: status2.as_u16(),
                    message: text2,
                })
            }
        })
        .await
    }

    /// Adds a contact (human friend or AI Bot) and creates/returns its 1:1 chat via `POST /api/v1/contacts/add`.
    pub async fn add_contact(
        &self,
        token: &str,
        payload: AddContactHttpRequest,
    ) -> Result<AddContactHttpResponse, HttpClientError> {
        self.add_contact_with_avatar(token, payload, None, None)
            .await
    }

    /// Adds a contact (human friend or AI Bot) with optional Grok dynamic avatar shape/color metadata.
    pub async fn add_contact_with_avatar(
        &self,
        token: &str,
        payload: AddContactHttpRequest,
        avatar_shape: Option<String>,
        avatar_color: Option<String>,
    ) -> Result<AddContactHttpResponse, HttpClientError> {
        #[derive(Serialize)]
        struct AddContactWithAvatarPayload {
            #[serde(flatten)]
            base: AddContactHttpRequest,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            avatar_shape: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            avatar_color: Option<String>,
            #[serde(default)]
            require_existing: bool,
        }

        let client = self.client.clone();
        let url = format!("{}/api/v1/contacts/add", self.base_url);
        let token_owned = token.to_string();
        let require_existing = !payload.is_bot;
        let body = AddContactWithAvatarPayload {
            base: payload,
            avatar_shape,
            avatar_color,
            require_existing,
        };

        self.run_on_tokio(async move {
            let resp = client
                .post(&url)
                .bearer_auth(&token_owned)
                .json(&body)
                .send()
                .await?;
            let status = resp.status();
            if status.is_success() {
                let data = resp.json::<AddContactHttpResponse>().await?;
                Ok(data)
            } else if status == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Creates a new group chat via `POST /api/v1/chats/create` with an optional Lead Agent `lead_user_id`.
    pub async fn create_group_with_options_token(
        &self,
        token: &str,
        title: &str,
        member_ids: Vec<u64>,
        member_usernames: Vec<String>,
        about: Option<String>,
        lead_user_id: Option<u64>,
    ) -> Result<ChatSummary, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/chats/create", self.base_url);
        let token_owned = token.to_string();
        let payload = CreateChatPayload {
            title: title.to_string(),
            chat_type: 1,
            member_ids,
            member_usernames,
            about,
            lead_user_id,
            client_nonce: None,
        };

        self.run_on_tokio(async move {
            let resp = client
                .post(&url)
                .bearer_auth(&token_owned)
                .json(&payload)
                .send()
                .await?;
            let status = resp.status();
            if status.is_success() {
                let val: serde_json::Value = resp.json().await?;
                let chat_id = val
                    .get("chat_id")
                    .and_then(|v| v.as_u64())
                    .or_else(|| val.get("id").and_then(|v| v.as_u64()))
                    .unwrap_or(0);
                let title_str = val
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&payload.title)
                    .to_string();
                let chat_type = val.get("chat_type").and_then(|v| v.as_u64()).unwrap_or(1) as u8;
                Ok(ChatSummary {
                    chat_id,
                    title: title_str,
                    chat_type,
                    unread_count: 0,
                    last_message: Some("群组已创建".to_string()),
                    is_group: Some(true),
                    is_bot: Some(false),
                    avatar_color: Some(0x9B59B6),
                    updated_at: None,
                })
            } else if status == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Creates an Alipay order for membership purchase via POST /api/alipay/create-order
    pub async fn create_alipay_order(
        &self,
        token: &str,
        plan: &str,
        platform: &str,
    ) -> Result<CreateAlipayOrderResponse, HttpClientError> {
        self.ensure_request_egress_allowed(&reqwest::Method::POST, "/api/alipay/create-order").await?;
        let client = self.client.clone();
        let url = format!("{}/api/alipay/create-order", self.base_url);
        let token_owned = token.to_string();
        let body = serde_json::json!({ "plan": plan, "platform": platform, });

        self.run_on_tokio(async move {
            let resp = client
                .post(&url)
                .bearer_auth(&token_owned)
                .json(&body)
                .send()
                .await?;
            let status = resp.status();
            if status.is_success() {
                let data = resp.json::<CreateAlipayOrderResponse>().await?;
                Ok(data)
            } else if status == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Queries the status of an Alipay order via GET /api/alipay/query-order
    pub async fn query_alipay_order(
        &self,
        token: &str,
        order_id: &str,
    ) -> Result<QueryAlipayOrderResponse, HttpClientError> {
        let client = self.client.clone();
        let url = format!(
            "{}/api/alipay/query-order?orderId={}",
            self.base_url, order_id
        );
        let token_owned = token.to_string();

        self.run_on_tokio(async move {
            let resp = client.get(&url).bearer_auth(&token_owned).send().await?;
            let status = resp.status();
            if status.is_success() {
                let data = resp.json::<QueryAlipayOrderResponse>().await?;
                Ok(data)
            } else if status == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Uses a membership redeem code via POST /api/admin/use-redeem-code
    pub async fn use_redeem_code(
        &self,
        token: &str,
        code: &str,
    ) -> Result<UseRedeemCodeResponse, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/admin/use-redeem-code", self.base_url);
        let token_owned = token.to_string();
        let body = serde_json::json!({ "code": code });

        self.run_on_tokio(async move {
            let resp = client
                .post(&url)
                .bearer_auth(&token_owned)
                .json(&body)
                .send()
                .await?;
            let status = resp.status();
            if status.is_success() {
                let data = resp.json::<UseRedeemCodeResponse>().await?;
                Ok(data)
            } else if status == StatusCode::CONFLICT {
                Err(HttpClientError::Conflict(
                    resp.text().await.unwrap_or_default(),
                ))
            } else if status == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Checks active membership status via GET /api/alipay/check-membership
    pub async fn check_membership(
        &self,
        token: &str,
    ) -> Result<CheckMembershipResponse, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/alipay/check-membership", self.base_url);
        let token_owned = token.to_string();

        self.run_on_tokio(async move {
            let resp = client.get(&url).bearer_auth(&token_owned).send().await?;
            let status = resp.status();
            if status.is_success() {
                let data = resp.json::<CheckMembershipResponse>().await?;
                Ok(data)
            } else if status == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Returns streaming media URL
    pub fn media_stream_url(&self, file_id: &str) -> String {
        format!("{}/api/v1/media/stream/{}", self.base_url, file_id)
    }

    pub async fn init_chunked_upload(
        &self,
        token: &str,
        req: &fabushi_proto::contracts::ChunkedUploadInitRequest,
    ) -> Result<fabushi_proto::contracts::MediaUploadInitResponse, HttpClientError> {
        self.request_json(
            reqwest::Method::POST,
            "/api/v1/media/upload/init",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn upload_chunk_part(
        &self,
        token: &str,
        upload_id: &str,
        part_index: u32,
        bytes: Vec<u8>,
    ) -> Result<(), HttpClientError> {
        let client = self.client.clone();
        let url = format!(
            "{}/api/v1/media/upload/{}/part/{}",
            self.base_url, upload_id, part_index
        );
        let token_owned = token.to_string();
        self.run_on_tokio(async move {
            let resp = client
                .put(&url)
                .bearer_auth(&token_owned)
                .body(bytes)
                .send()
                .await?;
            let status = resp.status();
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                return Err(crate::net::http_helpers::extract_api_error(status, &text));
            }
            Ok(())
        })
        .await
    }

    pub async fn get_chunked_upload_status(
        &self,
        token: &str,
        upload_id: &str,
    ) -> Result<fabushi_proto::contracts::ChunkedUploadStatusResponse, HttpClientError> {
        let path = format!("/api/v1/media/upload/{}/status", upload_id);
        self.request_json(reqwest::Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn complete_chunked_upload(
        &self,
        token: &str,
        upload_id: &str,
        filename: Option<&str>,
        mime_type: Option<&str>,
        chat_id: Option<i64>,
    ) -> Result<fabushi_proto::contracts::MediaUploadCompleteResponse, HttpClientError> {
        let path = format!("/api/v1/media/upload/{}/complete", upload_id);
        let mut body = serde_json::Map::new();
        if let Some(f) = filename {
            body.insert("filename".into(), serde_json::Value::String(f.to_string()));
        }
        if let Some(m) = mime_type {
            body.insert("mime_type".into(), serde_json::Value::String(m.to_string()));
        }
        if let Some(cid) = chat_id {
            body.insert("chat_id".into(), serde_json::Value::Number(cid.into()));
        }
        let val = serde_json::Value::Object(body);
        self.request_json(reqwest::Method::POST, &path, Some(token), Some(&val))
            .await
    }

    /// Uploads media binary chunks to CAS storage
    pub async fn upload_media(
        &self,
        token: &str,
        filename: &str,
        data: &[u8],
    ) -> Result<String, HttpClientError> {
        let client = self.client.clone();
        let base = self.base_url.clone();
        let token_owned = token.to_string();
        let filename_owned = filename.to_string();
        let data_vec = data.to_vec();

        self.run_on_tokio(async move {
            let init_url = format!("{}/api/v1/media/upload/init", base);
            let init_body =
                serde_json::json!({ "size_bytes": data_vec.len(), "filename": filename_owned, });
            let init_resp = client
                .post(&init_url)
                .bearer_auth(&token_owned)
                .json(&init_body)
                .send()
                .await?;
            if !init_resp.status().is_success() {
                return Err(HttpClientError::Api {
                    status: init_resp.status().as_u16(),
                    message: init_resp.text().await.unwrap_or_default(),
                });
            }
            let init_data: serde_json::Value = init_resp.json().await?;
            let upload_id = init_data["upload_id"]
                .as_str()
                .ok_or_else(|| HttpClientError::Api {
                    status: 500,
                    message: "missing upload_id in response".into(),
                })?
                .to_string();
            let chunk_size = init_data["chunk_size"]
                .as_u64()
                .unwrap_or(data_vec.len() as u64) as usize;

            let mut part_index = 0;
            let mut offset = 0;
            while offset < data_vec.len() {
                let end = (offset + chunk_size).min(data_vec.len());
                let chunk = data_vec[offset..end].to_vec();
                let part_url = format!(
                    "{}/api/v1/media/upload/{}/part/{}",
                    base, upload_id, part_index
                );
                let part_resp = client
                    .put(&part_url)
                    .bearer_auth(&token_owned)
                    .body(chunk)
                    .send()
                    .await?;
                if !part_resp.status().is_success() {
                    return Err(HttpClientError::Api {
                        status: part_resp.status().as_u16(),
                        message: part_resp.text().await.unwrap_or_default(),
                    });
                }
                offset = end;
                part_index += 1;
            }

            let comp_url = format!("{}/api/v1/media/upload/{}/complete", base, upload_id);
            let comp_resp = client
                .post(&comp_url)
                .bearer_auth(&token_owned)
                .send()
                .await?;
            if !comp_resp.status().is_success() {
                return Err(HttpClientError::Api {
                    status: comp_resp.status().as_u16(),
                    message: comp_resp.text().await.unwrap_or_default(),
                });
            }
            let comp_data: serde_json::Value = comp_resp.json().await?;
            let file_id = comp_data["file_id"]
                .as_str()
                .or_else(|| comp_data["sha256"].as_str())
                .unwrap_or_default()
                .to_string();
            Ok(file_id)
        })
        .await
    }

    /// Downloads media binary bytes from CAS storage
    pub async fn download_media(
        &self,
        token: &str,
        file_id: &str,
    ) -> Result<Vec<u8>, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/media/stream/{}", self.base_url, file_id);
        let token_owned = token.to_string();

        self.run_on_tokio(async move {
            let resp = client.get(&url).bearer_auth(&token_owned).send().await?;
            let status = resp.status();
            if status.is_success() {
                let bytes = resp.bytes().await?;
                Ok(bytes.to_vec())
            } else if status == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Gets chat details via GET /api/v1/chats/{chat_id}
    pub async fn get_chat(
        &self,
        token: &str,
        chat_id: i64,
    ) -> Result<ChatDetails, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/chats/{}", self.base_url, chat_id);
        let token_owned = token.to_string();

        self.run_on_tokio(async move {
            let resp = client.get(&url).bearer_auth(&token_owned).send().await?;
            let status = resp.status();
            if status.is_success() {
                let data = resp.json::<ChatDetails>().await?;
                Ok(data)
            } else if status == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Fetches GET /api/v1/chats/{chat_id} once and parses both detail and rich DTOs.
    pub async fn get_chat_with_rich(
        &self,
        token: &str,
        chat_id: i64,
    ) -> Result<
        (
            Option<ChatDetails>,
            Option<crate::net::hermes_client::HermesRichChatDto>,
        ),
        HttpClientError,
    > {
        let url = format!("{}/api/v1/chats/{}", self.base_url, chat_id);
        let text = self.get_authorized_text(token, &url).await?;
        let details = serde_json::from_str::<ChatDetails>(&text).ok();
        let rich = serde_json::from_str::<crate::net::hermes_client::HermesRichChatDto>(&text).ok();
        Ok((details, rich))
    }

    /// Updates chat information via PUT /api/v1/chats/{chat_id}
    pub async fn update_chat_info(
        &self,
        token: &str,
        chat_id: i64,
        title: Option<&str>,
        about: Option<&str>,
    ) -> Result<bool, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/chats/{}", self.base_url, chat_id);
        let token_owned = token.to_string();
        let mut body = serde_json::Map::new();
        if let Some(t) = title {
            body.insert(
                "title".to_string(),
                serde_json::Value::String(t.to_string()),
            );
        }
        if let Some(a) = about {
            body.insert(
                "about".to_string(),
                serde_json::Value::String(a.to_string()),
            );
        }

        self.run_on_tokio(async move {
            let resp = client
                .put(&url)
                .bearer_auth(&token_owned)
                .json(&body)
                .send()
                .await?;
            if resp.status().is_success() {
                Ok(true)
            } else if resp.status() == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: resp.status().as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Lists chat members via GET /api/v1/chats/{chat_id}/members
    pub async fn get_chat_members(
        &self,
        token: &str,
        chat_id: i64,
    ) -> Result<Vec<ChatMemberItem>, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/chats/{}/members", self.base_url, chat_id);
        let token_owned = token.to_string();

        self.run_on_tokio(async move {
            let resp = client.get(&url).bearer_auth(&token_owned).send().await?;
            let status = resp.status();
            if status.is_success() {
                let v: serde_json::Value = resp.json().await?;
                let members: Vec<ChatMemberItem> =
                    serde_json::from_value(v["members"].clone()).unwrap_or_default();
                Ok(members)
            } else if status == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Adds members to a chat via POST /api/v1/chats/{chat_id}/members
    pub async fn add_chat_members(
        &self,
        token: &str,
        chat_id: i64,
        user_ids: &[u64],
    ) -> Result<bool, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/chats/{}/members", self.base_url, chat_id);
        let token_owned = token.to_string();
        let body = serde_json::json!({ "user_ids": user_ids });

        self.run_on_tokio(async move {
            let resp = client
                .post(&url)
                .bearer_auth(&token_owned)
                .json(&body)
                .send()
                .await?;
            if resp.status().is_success() {
                Ok(true)
            } else if resp.status() == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: resp.status().as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Updates chat member role and permissions via PUT /api/v1/chats/{chat_id}/members/{user_id}
    pub async fn update_chat_member_role(
        &self,
        token: &str,
        chat_id: i64,
        user_id: u64,
        role: &str,
        admin_title: Option<&str>,
        admin_rights: Option<u64>,
    ) -> Result<bool, HttpClientError> {
        let client = self.client.clone();
        let url = format!(
            "{}/api/v1/chats/{}/members/{}",
            self.base_url, chat_id, user_id
        );
        let token_owned = token.to_string();
        let mut body = serde_json::json!({ "role": role });
        if let Some(t) = admin_title {
            body["admin_title"] = serde_json::Value::String(t.to_string());
        }
        if let Some(r) = admin_rights {
            body["admin_rights"] = serde_json::Value::Number(r.into());
        }

        self.run_on_tokio(async move {
            let resp = client
                .put(&url)
                .bearer_auth(&token_owned)
                .json(&body)
                .send()
                .await?;
            if resp.status().is_success() {
                Ok(true)
            } else if resp.status() == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: resp.status().as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Removes a member from chat via DELETE /api/v1/chats/{chat_id}/members/{user_id}
    pub async fn remove_chat_member(
        &self,
        token: &str,
        chat_id: i64,
        user_id: u64,
    ) -> Result<bool, HttpClientError> {
        let client = self.client.clone();
        let url = format!(
            "{}/api/v1/chats/{}/members/{}",
            self.base_url, chat_id, user_id
        );
        let token_owned = token.to_string();

        self.run_on_tokio(async move {
            let resp = client.delete(&url).bearer_auth(&token_owned).send().await?;
            if resp.status().is_success() {
                Ok(true)
            } else if resp.status() == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: resp.status().as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Lists forum topics for a forum chat via GET /api/v1/chats/{chat_id}/topics
    pub async fn list_forum_topics(
        &self,
        token: &str,
        chat_id: i64,
    ) -> Result<Vec<ForumTopicItem>, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/chats/{}/topics", self.base_url, chat_id);
        let token_owned = token.to_string();

        self.run_on_tokio(async move {
            let resp = client.get(&url).bearer_auth(&token_owned).send().await?;
            let status = resp.status();
            if status.is_success() {
                let v: serde_json::Value = resp.json().await?;
                let topics: Vec<ForumTopicItem> =
                    serde_json::from_value(v["topics"].clone()).unwrap_or_default();
                Ok(topics)
            } else if status == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Creates a forum topic via POST /api/v1/chats/{chat_id}/topics
    pub async fn create_forum_topic(
        &self,
        token: &str,
        chat_id: i64,
        title: &str,
        icon_color: i32,
        icon_emoji_id: Option<i64>,
    ) -> Result<ForumTopicItem, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/chats/{}/topics", self.base_url, chat_id);
        let token_owned = token.to_string();
        let body = serde_json::json!({
            "title": title,
            "icon_color": icon_color,
            "icon_emoji_id": icon_emoji_id,
        });

        self.run_on_tokio(async move {
            let resp = client
                .post(&url)
                .bearer_auth(&token_owned)
                .json(&body)
                .send()
                .await?;
            let status = resp.status();
            if status == StatusCode::CREATED || status == StatusCode::OK {
                let data = resp.json::<ForumTopicItem>().await?;
                Ok(data)
            } else if status == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Updates a forum topic via PUT /api/v1/chats/{chat_id}/topics/{topic_id}
    pub async fn update_forum_topic(
        &self,
        token: &str,
        chat_id: i64,
        topic_id: i64,
        title: Option<&str>,
        is_pinned: Option<bool>,
        is_closed: Option<bool>,
    ) -> Result<bool, HttpClientError> {
        let client = self.client.clone();
        let url = format!(
            "{}/api/v1/chats/{}/topics/{}",
            self.base_url, chat_id, topic_id
        );
        let token_owned = token.to_string();
        let mut body = serde_json::Map::new();
        if let Some(t) = title {
            body.insert(
                "title".to_string(),
                serde_json::Value::String(t.to_string()),
            );
        }
        if let Some(p) = is_pinned {
            body.insert("is_pinned".to_string(), serde_json::Value::Bool(p));
        }
        if let Some(c) = is_closed {
            body.insert("is_closed".to_string(), serde_json::Value::Bool(c));
        }

        self.run_on_tokio(async move {
            let resp = client
                .put(&url)
                .bearer_auth(&token_owned)
                .json(&body)
                .send()
                .await?;
            if resp.status().is_success() {
                Ok(true)
            } else if resp.status() == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: resp.status().as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Deletes a forum topic via DELETE /api/v1/chats/{chat_id}/topics/{topic_id}
    pub async fn delete_forum_topic(
        &self,
        token: &str,
        chat_id: i64,
        topic_id: i64,
    ) -> Result<bool, HttpClientError> {
        let client = self.client.clone();
        let url = format!(
            "{}/api/v1/chats/{}/topics/{}",
            self.base_url, chat_id, topic_id
        );
        let token_owned = token.to_string();

        self.run_on_tokio(async move {
            let resp = client.delete(&url).bearer_auth(&token_owned).send().await?;
            if resp.status().is_success() {
                Ok(true)
            } else if resp.status() == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: resp.status().as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }

    /// Updates current user profile via PUT /api/v1/auth/profile
    pub async fn update_profile(
        &self,
        token: &str,
        req: &UpdateProfileRequest,
    ) -> Result<bool, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/api/v1/auth/profile", self.base_url);
        let token_owned = token.to_string();
        let req_owned = req.clone();

        self.run_on_tokio(async move {
            let resp = client
                .put(&url)
                .bearer_auth(&token_owned)
                .json(&req_owned)
                .send()
                .await?;
            if resp.status().is_success() {
                Ok(true)
            } else if resp.status() == StatusCode::UNAUTHORIZED {
                Err(HttpClientError::Unauthorized(
                    resp.text().await.unwrap_or_default(),
                ))
            } else {
                Err(HttpClientError::Api {
                    status: resp.status().as_u16(),
                    message: resp.text().await.unwrap_or_default(),
                })
            }
        })
        .await
    }
}

#[cfg(test)]
mod bot_rename_wire_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn test_get_chats_resolves_bot_peer_display_name_over_stale_legacy_title() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let (addr, server_handle) = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("local_addr");
            let body = serde_json::json!({
                "chats": [
                    {
                        "chat_id": 777,
                        "title": "全球法布施 cli",
                        "peer_display_name": "宝典",
                        "chat_type": 4,
                        "is_bot": true,
                        "is_group": false,
                        "unread_count": 0
                    },
                    {
                        "chat_id": 700_000_042,
                        "title": "Telegram Official Bot",
                        "peer_display_name": "Fabushi AI",
                        "chat_type": 0,
                        "is_bot": true,
                        "is_group": false,
                        "unread_count": 0
                    },
                    {
                        "chat_id": 888,
                        "title": "Core Group",
                        "peer_display_name": "宝典",
                        "chat_type": 1,
                        "is_bot": false,
                        "is_group": true,
                        "unread_count": 0
                    }
                ],
                "total": 3
            })
            .to_string();
            let handle = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.expect("write");
            });
            (addr, handle)
        });

        let client = HttpClient::new(format!("http://{addr}"));
        let chats = rt
            .block_on(client.get_chats("test-token"))
            .expect("get_chats ok");
        rt.block_on(server_handle).expect("server join");

        assert_eq!(chats.len(), 3);
        let bot_chat = chats.iter().find(|c| c.chat_id == 777).unwrap();
        assert_eq!(bot_chat.title, "宝典");
        let welcome_chat = chats.iter().find(|c| c.chat_id == 700_000_042).unwrap();
        assert_eq!(welcome_chat.title, "Telegram Official Bot");
        let group_chat = chats.iter().find(|c| c.chat_id == 888).unwrap();
        assert_eq!(group_chat.title, "Core Group");
    }
}

#[cfg(test)]
mod proxy_env_inheritance_tests {
    use super::*;
    use crate::net::proxy::ClientProxyConfig;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvGuard {
        key: &'static str,
        prev: Option<String>,
    }

    impl EnvGuard {
        fn set(key: &'static str, val: Option<&str>) -> Self {
            let prev = std::env::var(key).ok();
            unsafe {
                match val {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
            Self { key, prev }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.prev {
                    Some(v) => std::env::set_var(self.key, v),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    #[test]
    fn http_client_none_proxy_honors_env_while_explicit_proxy_and_direct_override() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");

        let (env_proxy_addr, env_proxy_task) = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind env proxy");
            let addr = listener.local_addr().expect("local_addr");
            let task = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.expect("accept env proxy");
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = sock.write_all(resp.as_bytes()).await;
                req
            });
            (addr, task)
        });

        let (explicit_proxy_addr, explicit_proxy_task) = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind explicit proxy");
            let addr = listener.local_addr().expect("local_addr");
            let task = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.expect("accept explicit proxy");
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = sock.write_all(resp.as_bytes()).await;
                req
            });
            (addr, task)
        });

        let _g_http = EnvGuard::set("HTTP_PROXY", Some(&format!("http://{env_proxy_addr}")));
        let _g_http_l = EnvGuard::set("http_proxy", None);
        let _g_all = EnvGuard::set("ALL_PROXY", None);
        let _g_all_l = EnvGuard::set("all_proxy", None);
        // Keep loopback bypassing HTTP_PROXY so sibling parallel tests talking to 127.0.0.1 are unaffected.
        let _g_no = EnvGuard::set("NO_PROXY", Some("127.0.0.1,localhost"));
        let _g_no_l = EnvGuard::set("no_proxy", None);

        // 1. No explicit proxy -> uses HTTP_PROXY from env
        let env_client = HttpClient::new_with_proxy(
            "http://proxy-env-check.invalid".to_string(),
            Duration::from_secs(3),
            Some(rt.handle().clone()),
            None,
        );
        let ok = rt.block_on(env_client.check_health()).expect("env proxy should succeed");
        assert!(ok);
        let seen_env_req = rt.block_on(env_proxy_task).expect("env proxy task");
        assert!(
            seen_env_req.contains("proxy-env-check.invalid/health"),
            "expected proxied request to hit env proxy, got: {seen_env_req}"
        );

        // 2. Explicit Http proxy -> takes precedence over HTTP_PROXY
        let explicit_cfg = ClientProxyConfig::http("127.0.0.1", explicit_proxy_addr.port());
        let explicit_client = HttpClient::new_with_proxy(
            "http://proxy-explicit-check.invalid".to_string(),
            Duration::from_secs(3),
            Some(rt.handle().clone()),
            Some(explicit_cfg),
        );
        let ok2 = rt.block_on(explicit_client.check_health()).expect("explicit proxy should succeed");
        assert!(ok2);
        let seen_explicit_req = rt.block_on(explicit_proxy_task).expect("explicit proxy task");
        assert!(
            seen_explicit_req.contains("proxy-explicit-check.invalid/health"),
            "expected request to hit explicit proxy, got: {seen_explicit_req}"
        );

        // 3. Explicit Direct -> bypasses HTTP_PROXY (fails DNS on .invalid instead of using proxy)
        let direct_client = HttpClient::new_with_proxy(
            "http://proxy-direct-check.invalid".to_string(),
            Duration::from_secs(2),
            Some(rt.handle().clone()),
            Some(ClientProxyConfig::direct()),
        );
        assert!(
            rt.block_on(direct_client.check_health()).is_err(),
            "explicit Direct should bypass HTTP_PROXY"
        );
    }
}
