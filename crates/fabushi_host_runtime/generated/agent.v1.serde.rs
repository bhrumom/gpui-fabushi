impl serde::Serialize for ExecClientControlMessage {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if self.message.is_some() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ExecClientControlMessage", len)?;
        if let Some(v) = self.message.as_ref() {
            match v {
                exec_client_control_message::Message::StreamClose(v) => {
                    struct_ser.serialize_field("streamClose", v)?;
                }
                exec_client_control_message::Message::Throw(v) => {
                    struct_ser.serialize_field("throw", v)?;
                }
                exec_client_control_message::Message::Heartbeat(v) => {
                    struct_ser.serialize_field("heartbeat", v)?;
                }
            }
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ExecClientControlMessage {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "stream_close",
            "streamClose",
            "throw",
            "heartbeat",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            StreamClose,
            Throw,
            Heartbeat,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "streamClose" | "stream_close" => Ok(GeneratedField::StreamClose),
                            "throw" => Ok(GeneratedField::Throw),
                            "heartbeat" => Ok(GeneratedField::Heartbeat),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ExecClientControlMessage;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ExecClientControlMessage")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ExecClientControlMessage, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut message__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::StreamClose => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("streamClose"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_control_message::Message::StreamClose)
;
                        }
                        GeneratedField::Throw => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("throw"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_control_message::Message::Throw)
;
                        }
                        GeneratedField::Heartbeat => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("heartbeat"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_control_message::Message::Heartbeat)
;
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ExecClientControlMessage {
                    message: message__,
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ExecClientControlMessage", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ExecClientHeartbeat {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if self.id != 0 {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ExecClientHeartbeat", len)?;
        if self.id != 0 {
            struct_ser.serialize_field("id", &self.id)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ExecClientHeartbeat {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "id",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Id,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "id" => Ok(GeneratedField::Id),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ExecClientHeartbeat;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ExecClientHeartbeat")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ExecClientHeartbeat, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut id__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Id => {
                            if id__.is_some() {
                                return Err(serde::de::Error::duplicate_field("id"));
                            }
                            id__ = 
                                Some(map_.next_value::<::pbjson::private::NumberDeserialize<_>>()?.0)
                            ;
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ExecClientHeartbeat {
                    id: id__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ExecClientHeartbeat", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ExecClientMessage {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if self.id != 0 {
            len += 1;
        }
        if !self.exec_id.is_empty() {
            len += 1;
        }
        if self.local_execution_time_ms.is_some() {
            len += 1;
        }
        if !self.hook_additional_contexts.is_empty() {
            len += 1;
        }
        if self.message.is_some() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ExecClientMessage", len)?;
        if self.id != 0 {
            struct_ser.serialize_field("id", &self.id)?;
        }
        if !self.exec_id.is_empty() {
            struct_ser.serialize_field("execId", &self.exec_id)?;
        }
        if let Some(v) = self.local_execution_time_ms.as_ref() {
            struct_ser.serialize_field("localExecutionTimeMs", v)?;
        }
        if !self.hook_additional_contexts.is_empty() {
            struct_ser.serialize_field("hookAdditionalContexts", &self.hook_additional_contexts)?;
        }
        if let Some(v) = self.message.as_ref() {
            match v {
                exec_client_message::Message::ShellResult(v) => {
                    struct_ser.serialize_field("shellResult", v)?;
                }
                exec_client_message::Message::WriteResult(v) => {
                    struct_ser.serialize_field("writeResult", v)?;
                }
                exec_client_message::Message::DeleteResult(v) => {
                    struct_ser.serialize_field("deleteResult", v)?;
                }
                exec_client_message::Message::GrepResult(v) => {
                    struct_ser.serialize_field("grepResult", v)?;
                }
                exec_client_message::Message::ReadResult(v) => {
                    struct_ser.serialize_field("readResult", v)?;
                }
                exec_client_message::Message::RedactedReadResult(v) => {
                    struct_ser.serialize_field("redactedReadResult", v)?;
                }
                exec_client_message::Message::LsResult(v) => {
                    struct_ser.serialize_field("lsResult", v)?;
                }
                exec_client_message::Message::DiagnosticsResult(v) => {
                    struct_ser.serialize_field("diagnosticsResult", v)?;
                }
                exec_client_message::Message::RequestContextResult(v) => {
                    struct_ser.serialize_field("requestContextResult", v)?;
                }
                exec_client_message::Message::McpResult(v) => {
                    struct_ser.serialize_field("mcpResult", v)?;
                }
                exec_client_message::Message::ShellStream(v) => {
                    struct_ser.serialize_field("shellStream", v)?;
                }
                exec_client_message::Message::BackgroundShellSpawnResult(v) => {
                    struct_ser.serialize_field("backgroundShellSpawnResult", v)?;
                }
                exec_client_message::Message::ListMcpResourcesExecResult(v) => {
                    struct_ser.serialize_field("listMcpResourcesExecResult", v)?;
                }
                exec_client_message::Message::ReadMcpResourceExecResult(v) => {
                    struct_ser.serialize_field("readMcpResourceExecResult", v)?;
                }
                exec_client_message::Message::McpStateExecResult(v) => {
                    struct_ser.serialize_field("mcpStateExecResult", v)?;
                }
                exec_client_message::Message::FetchResult(v) => {
                    struct_ser.serialize_field("fetchResult", v)?;
                }
                exec_client_message::Message::RecordScreenResult(v) => {
                    struct_ser.serialize_field("recordScreenResult", v)?;
                }
                exec_client_message::Message::ComputerUseResult(v) => {
                    struct_ser.serialize_field("computerUseResult", v)?;
                }
                exec_client_message::Message::WriteShellStdinResult(v) => {
                    struct_ser.serialize_field("writeShellStdinResult", v)?;
                }
                exec_client_message::Message::ExecuteHookResult(v) => {
                    struct_ser.serialize_field("executeHookResult", v)?;
                }
                exec_client_message::Message::SubagentResult(v) => {
                    struct_ser.serialize_field("subagentResult", v)?;
                }
                exec_client_message::Message::ForceBackgroundShellResult(v) => {
                    struct_ser.serialize_field("forceBackgroundShellResult", v)?;
                }
                exec_client_message::Message::ForceBackgroundSubagentResult(v) => {
                    struct_ser.serialize_field("forceBackgroundSubagentResult", v)?;
                }
                exec_client_message::Message::SubagentAwaitResult(v) => {
                    struct_ser.serialize_field("subagentAwaitResult", v)?;
                }
                exec_client_message::Message::SmartModeClassifierResult(v) => {
                    struct_ser.serialize_field("smartModeClassifierResult", v)?;
                }
                exec_client_message::Message::CanvasDiagnosticsResult(v) => {
                    struct_ser.serialize_field("canvasDiagnosticsResult", v)?;
                }
                exec_client_message::Message::ShellAllowlistPrecheckResult(v) => {
                    struct_ser.serialize_field("shellAllowlistPrecheckResult", v)?;
                }
                exec_client_message::Message::McpAllowlistPrecheckResult(v) => {
                    struct_ser.serialize_field("mcpAllowlistPrecheckResult", v)?;
                }
                exec_client_message::Message::WebFetchAllowlistPrecheckResult(v) => {
                    struct_ser.serialize_field("webFetchAllowlistPrecheckResult", v)?;
                }
                exec_client_message::Message::GitDiffResponse(v) => {
                    struct_ser.serialize_field("gitDiffResponse", v)?;
                }
                exec_client_message::Message::PiReadResult(v) => {
                    struct_ser.serialize_field("piReadResult", v)?;
                }
                exec_client_message::Message::PiBashResult(v) => {
                    struct_ser.serialize_field("piBashResult", v)?;
                }
                exec_client_message::Message::PiEditResult(v) => {
                    struct_ser.serialize_field("piEditResult", v)?;
                }
                exec_client_message::Message::PiWriteResult(v) => {
                    struct_ser.serialize_field("piWriteResult", v)?;
                }
                exec_client_message::Message::PiGrepResult(v) => {
                    struct_ser.serialize_field("piGrepResult", v)?;
                }
                exec_client_message::Message::PiFindResult(v) => {
                    struct_ser.serialize_field("piFindResult", v)?;
                }
                exec_client_message::Message::PiLsResult(v) => {
                    struct_ser.serialize_field("piLsResult", v)?;
                }
                exec_client_message::Message::ConversationSearchResult(v) => {
                    struct_ser.serialize_field("conversationSearchResult", v)?;
                }
                exec_client_message::Message::AgentStoreConflictResult(v) => {
                    struct_ser.serialize_field("agentStoreConflictResult", v)?;
                }
                exec_client_message::Message::MiniSweAgentBashResult(v) => {
                    struct_ser.serialize_field("miniSweAgentBashResult", v)?;
                }
                exec_client_message::Message::AdoptResult(v) => {
                    struct_ser.serialize_field("adoptResult", v)?;
                }
            }
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ExecClientMessage {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "id",
            "exec_id",
            "execId",
            "local_execution_time_ms",
            "localExecutionTimeMs",
            "hook_additional_contexts",
            "hookAdditionalContexts",
            "shell_result",
            "shellResult",
            "write_result",
            "writeResult",
            "delete_result",
            "deleteResult",
            "grep_result",
            "grepResult",
            "read_result",
            "readResult",
            "redacted_read_result",
            "redactedReadResult",
            "ls_result",
            "lsResult",
            "diagnostics_result",
            "diagnosticsResult",
            "request_context_result",
            "requestContextResult",
            "mcp_result",
            "mcpResult",
            "shell_stream",
            "shellStream",
            "background_shell_spawn_result",
            "backgroundShellSpawnResult",
            "list_mcp_resources_exec_result",
            "listMcpResourcesExecResult",
            "read_mcp_resource_exec_result",
            "readMcpResourceExecResult",
            "mcp_state_exec_result",
            "mcpStateExecResult",
            "fetch_result",
            "fetchResult",
            "record_screen_result",
            "recordScreenResult",
            "computer_use_result",
            "computerUseResult",
            "write_shell_stdin_result",
            "writeShellStdinResult",
            "execute_hook_result",
            "executeHookResult",
            "subagent_result",
            "subagentResult",
            "force_background_shell_result",
            "forceBackgroundShellResult",
            "force_background_subagent_result",
            "forceBackgroundSubagentResult",
            "subagent_await_result",
            "subagentAwaitResult",
            "smart_mode_classifier_result",
            "smartModeClassifierResult",
            "canvas_diagnostics_result",
            "canvasDiagnosticsResult",
            "shell_allowlist_precheck_result",
            "shellAllowlistPrecheckResult",
            "mcp_allowlist_precheck_result",
            "mcpAllowlistPrecheckResult",
            "web_fetch_allowlist_precheck_result",
            "webFetchAllowlistPrecheckResult",
            "git_diff_response",
            "gitDiffResponse",
            "pi_read_result",
            "piReadResult",
            "pi_bash_result",
            "piBashResult",
            "pi_edit_result",
            "piEditResult",
            "pi_write_result",
            "piWriteResult",
            "pi_grep_result",
            "piGrepResult",
            "pi_find_result",
            "piFindResult",
            "pi_ls_result",
            "piLsResult",
            "conversation_search_result",
            "conversationSearchResult",
            "agent_store_conflict_result",
            "agentStoreConflictResult",
            "mini_swe_agent_bash_result",
            "miniSweAgentBashResult",
            "adopt_result",
            "adoptResult",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Id,
            ExecId,
            LocalExecutionTimeMs,
            HookAdditionalContexts,
            ShellResult,
            WriteResult,
            DeleteResult,
            GrepResult,
            ReadResult,
            RedactedReadResult,
            LsResult,
            DiagnosticsResult,
            RequestContextResult,
            McpResult,
            ShellStream,
            BackgroundShellSpawnResult,
            ListMcpResourcesExecResult,
            ReadMcpResourceExecResult,
            McpStateExecResult,
            FetchResult,
            RecordScreenResult,
            ComputerUseResult,
            WriteShellStdinResult,
            ExecuteHookResult,
            SubagentResult,
            ForceBackgroundShellResult,
            ForceBackgroundSubagentResult,
            SubagentAwaitResult,
            SmartModeClassifierResult,
            CanvasDiagnosticsResult,
            ShellAllowlistPrecheckResult,
            McpAllowlistPrecheckResult,
            WebFetchAllowlistPrecheckResult,
            GitDiffResponse,
            PiReadResult,
            PiBashResult,
            PiEditResult,
            PiWriteResult,
            PiGrepResult,
            PiFindResult,
            PiLsResult,
            ConversationSearchResult,
            AgentStoreConflictResult,
            MiniSweAgentBashResult,
            AdoptResult,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "id" => Ok(GeneratedField::Id),
                            "execId" | "exec_id" => Ok(GeneratedField::ExecId),
                            "localExecutionTimeMs" | "local_execution_time_ms" => Ok(GeneratedField::LocalExecutionTimeMs),
                            "hookAdditionalContexts" | "hook_additional_contexts" => Ok(GeneratedField::HookAdditionalContexts),
                            "shellResult" | "shell_result" => Ok(GeneratedField::ShellResult),
                            "writeResult" | "write_result" => Ok(GeneratedField::WriteResult),
                            "deleteResult" | "delete_result" => Ok(GeneratedField::DeleteResult),
                            "grepResult" | "grep_result" => Ok(GeneratedField::GrepResult),
                            "readResult" | "read_result" => Ok(GeneratedField::ReadResult),
                            "redactedReadResult" | "redacted_read_result" => Ok(GeneratedField::RedactedReadResult),
                            "lsResult" | "ls_result" => Ok(GeneratedField::LsResult),
                            "diagnosticsResult" | "diagnostics_result" => Ok(GeneratedField::DiagnosticsResult),
                            "requestContextResult" | "request_context_result" => Ok(GeneratedField::RequestContextResult),
                            "mcpResult" | "mcp_result" => Ok(GeneratedField::McpResult),
                            "shellStream" | "shell_stream" => Ok(GeneratedField::ShellStream),
                            "backgroundShellSpawnResult" | "background_shell_spawn_result" => Ok(GeneratedField::BackgroundShellSpawnResult),
                            "listMcpResourcesExecResult" | "list_mcp_resources_exec_result" => Ok(GeneratedField::ListMcpResourcesExecResult),
                            "readMcpResourceExecResult" | "read_mcp_resource_exec_result" => Ok(GeneratedField::ReadMcpResourceExecResult),
                            "mcpStateExecResult" | "mcp_state_exec_result" => Ok(GeneratedField::McpStateExecResult),
                            "fetchResult" | "fetch_result" => Ok(GeneratedField::FetchResult),
                            "recordScreenResult" | "record_screen_result" => Ok(GeneratedField::RecordScreenResult),
                            "computerUseResult" | "computer_use_result" => Ok(GeneratedField::ComputerUseResult),
                            "writeShellStdinResult" | "write_shell_stdin_result" => Ok(GeneratedField::WriteShellStdinResult),
                            "executeHookResult" | "execute_hook_result" => Ok(GeneratedField::ExecuteHookResult),
                            "subagentResult" | "subagent_result" => Ok(GeneratedField::SubagentResult),
                            "forceBackgroundShellResult" | "force_background_shell_result" => Ok(GeneratedField::ForceBackgroundShellResult),
                            "forceBackgroundSubagentResult" | "force_background_subagent_result" => Ok(GeneratedField::ForceBackgroundSubagentResult),
                            "subagentAwaitResult" | "subagent_await_result" => Ok(GeneratedField::SubagentAwaitResult),
                            "smartModeClassifierResult" | "smart_mode_classifier_result" => Ok(GeneratedField::SmartModeClassifierResult),
                            "canvasDiagnosticsResult" | "canvas_diagnostics_result" => Ok(GeneratedField::CanvasDiagnosticsResult),
                            "shellAllowlistPrecheckResult" | "shell_allowlist_precheck_result" => Ok(GeneratedField::ShellAllowlistPrecheckResult),
                            "mcpAllowlistPrecheckResult" | "mcp_allowlist_precheck_result" => Ok(GeneratedField::McpAllowlistPrecheckResult),
                            "webFetchAllowlistPrecheckResult" | "web_fetch_allowlist_precheck_result" => Ok(GeneratedField::WebFetchAllowlistPrecheckResult),
                            "gitDiffResponse" | "git_diff_response" => Ok(GeneratedField::GitDiffResponse),
                            "piReadResult" | "pi_read_result" => Ok(GeneratedField::PiReadResult),
                            "piBashResult" | "pi_bash_result" => Ok(GeneratedField::PiBashResult),
                            "piEditResult" | "pi_edit_result" => Ok(GeneratedField::PiEditResult),
                            "piWriteResult" | "pi_write_result" => Ok(GeneratedField::PiWriteResult),
                            "piGrepResult" | "pi_grep_result" => Ok(GeneratedField::PiGrepResult),
                            "piFindResult" | "pi_find_result" => Ok(GeneratedField::PiFindResult),
                            "piLsResult" | "pi_ls_result" => Ok(GeneratedField::PiLsResult),
                            "conversationSearchResult" | "conversation_search_result" => Ok(GeneratedField::ConversationSearchResult),
                            "agentStoreConflictResult" | "agent_store_conflict_result" => Ok(GeneratedField::AgentStoreConflictResult),
                            "miniSweAgentBashResult" | "mini_swe_agent_bash_result" => Ok(GeneratedField::MiniSweAgentBashResult),
                            "adoptResult" | "adopt_result" => Ok(GeneratedField::AdoptResult),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ExecClientMessage;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ExecClientMessage")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ExecClientMessage, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut id__ = None;
                let mut exec_id__ = None;
                let mut local_execution_time_ms__ = None;
                let mut hook_additional_contexts__ = None;
                let mut message__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Id => {
                            if id__.is_some() {
                                return Err(serde::de::Error::duplicate_field("id"));
                            }
                            id__ = 
                                Some(map_.next_value::<::pbjson::private::NumberDeserialize<_>>()?.0)
                            ;
                        }
                        GeneratedField::ExecId => {
                            if exec_id__.is_some() {
                                return Err(serde::de::Error::duplicate_field("execId"));
                            }
                            exec_id__ = Some(map_.next_value()?);
                        }
                        GeneratedField::LocalExecutionTimeMs => {
                            if local_execution_time_ms__.is_some() {
                                return Err(serde::de::Error::duplicate_field("localExecutionTimeMs"));
                            }
                            local_execution_time_ms__ = 
                                map_.next_value::<::std::option::Option<::pbjson::private::NumberDeserialize<_>>>()?.map(|x| x.0)
                            ;
                        }
                        GeneratedField::HookAdditionalContexts => {
                            if hook_additional_contexts__.is_some() {
                                return Err(serde::de::Error::duplicate_field("hookAdditionalContexts"));
                            }
                            hook_additional_contexts__ = Some(map_.next_value()?);
                        }
                        GeneratedField::ShellResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("shellResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::ShellResult)
;
                        }
                        GeneratedField::WriteResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("writeResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::WriteResult)
;
                        }
                        GeneratedField::DeleteResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("deleteResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::DeleteResult)
;
                        }
                        GeneratedField::GrepResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("grepResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::GrepResult)
;
                        }
                        GeneratedField::ReadResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("readResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::ReadResult)
;
                        }
                        GeneratedField::RedactedReadResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("redactedReadResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::RedactedReadResult)
;
                        }
                        GeneratedField::LsResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("lsResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::LsResult)
;
                        }
                        GeneratedField::DiagnosticsResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("diagnosticsResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::DiagnosticsResult)
;
                        }
                        GeneratedField::RequestContextResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("requestContextResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::RequestContextResult)
;
                        }
                        GeneratedField::McpResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("mcpResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::McpResult)
;
                        }
                        GeneratedField::ShellStream => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("shellStream"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::ShellStream)
;
                        }
                        GeneratedField::BackgroundShellSpawnResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("backgroundShellSpawnResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::BackgroundShellSpawnResult)
;
                        }
                        GeneratedField::ListMcpResourcesExecResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("listMcpResourcesExecResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::ListMcpResourcesExecResult)
;
                        }
                        GeneratedField::ReadMcpResourceExecResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("readMcpResourceExecResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::ReadMcpResourceExecResult)
;
                        }
                        GeneratedField::McpStateExecResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("mcpStateExecResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::McpStateExecResult)
;
                        }
                        GeneratedField::FetchResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("fetchResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::FetchResult)
;
                        }
                        GeneratedField::RecordScreenResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("recordScreenResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::RecordScreenResult)
;
                        }
                        GeneratedField::ComputerUseResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("computerUseResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::ComputerUseResult)
;
                        }
                        GeneratedField::WriteShellStdinResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("writeShellStdinResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::WriteShellStdinResult)
;
                        }
                        GeneratedField::ExecuteHookResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("executeHookResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::ExecuteHookResult)
;
                        }
                        GeneratedField::SubagentResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("subagentResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::SubagentResult)
;
                        }
                        GeneratedField::ForceBackgroundShellResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("forceBackgroundShellResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::ForceBackgroundShellResult)
;
                        }
                        GeneratedField::ForceBackgroundSubagentResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("forceBackgroundSubagentResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::ForceBackgroundSubagentResult)
;
                        }
                        GeneratedField::SubagentAwaitResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("subagentAwaitResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::SubagentAwaitResult)
;
                        }
                        GeneratedField::SmartModeClassifierResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("smartModeClassifierResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::SmartModeClassifierResult)
;
                        }
                        GeneratedField::CanvasDiagnosticsResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("canvasDiagnosticsResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::CanvasDiagnosticsResult)
;
                        }
                        GeneratedField::ShellAllowlistPrecheckResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("shellAllowlistPrecheckResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::ShellAllowlistPrecheckResult)
;
                        }
                        GeneratedField::McpAllowlistPrecheckResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("mcpAllowlistPrecheckResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::McpAllowlistPrecheckResult)
;
                        }
                        GeneratedField::WebFetchAllowlistPrecheckResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("webFetchAllowlistPrecheckResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::WebFetchAllowlistPrecheckResult)
;
                        }
                        GeneratedField::GitDiffResponse => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("gitDiffResponse"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::GitDiffResponse)
;
                        }
                        GeneratedField::PiReadResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piReadResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::PiReadResult)
;
                        }
                        GeneratedField::PiBashResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piBashResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::PiBashResult)
;
                        }
                        GeneratedField::PiEditResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piEditResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::PiEditResult)
;
                        }
                        GeneratedField::PiWriteResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piWriteResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::PiWriteResult)
;
                        }
                        GeneratedField::PiGrepResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piGrepResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::PiGrepResult)
;
                        }
                        GeneratedField::PiFindResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piFindResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::PiFindResult)
;
                        }
                        GeneratedField::PiLsResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piLsResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::PiLsResult)
;
                        }
                        GeneratedField::ConversationSearchResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("conversationSearchResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::ConversationSearchResult)
;
                        }
                        GeneratedField::AgentStoreConflictResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("agentStoreConflictResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::AgentStoreConflictResult)
;
                        }
                        GeneratedField::MiniSweAgentBashResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("miniSweAgentBashResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::MiniSweAgentBashResult)
;
                        }
                        GeneratedField::AdoptResult => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("adoptResult"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_client_message::Message::AdoptResult)
;
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ExecClientMessage {
                    id: id__.unwrap_or_default(),
                    exec_id: exec_id__.unwrap_or_default(),
                    local_execution_time_ms: local_execution_time_ms__,
                    hook_additional_contexts: hook_additional_contexts__.unwrap_or_default(),
                    message: message__,
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ExecClientMessage", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ExecClientStreamClose {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if self.id != 0 {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ExecClientStreamClose", len)?;
        if self.id != 0 {
            struct_ser.serialize_field("id", &self.id)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ExecClientStreamClose {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "id",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Id,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "id" => Ok(GeneratedField::Id),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ExecClientStreamClose;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ExecClientStreamClose")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ExecClientStreamClose, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut id__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Id => {
                            if id__.is_some() {
                                return Err(serde::de::Error::duplicate_field("id"));
                            }
                            id__ = 
                                Some(map_.next_value::<::pbjson::private::NumberDeserialize<_>>()?.0)
                            ;
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ExecClientStreamClose {
                    id: id__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ExecClientStreamClose", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ExecClientThrow {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if self.id != 0 {
            len += 1;
        }
        if !self.error.is_empty() {
            len += 1;
        }
        if self.stack_trace.is_some() {
            len += 1;
        }
        if self.error_code.is_some() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ExecClientThrow", len)?;
        if self.id != 0 {
            struct_ser.serialize_field("id", &self.id)?;
        }
        if !self.error.is_empty() {
            struct_ser.serialize_field("error", &self.error)?;
        }
        if let Some(v) = self.stack_trace.as_ref() {
            struct_ser.serialize_field("stackTrace", v)?;
        }
        if let Some(v) = self.error_code.as_ref() {
            struct_ser.serialize_field("errorCode", v)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ExecClientThrow {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "id",
            "error",
            "stack_trace",
            "stackTrace",
            "error_code",
            "errorCode",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Id,
            Error,
            StackTrace,
            ErrorCode,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "id" => Ok(GeneratedField::Id),
                            "error" => Ok(GeneratedField::Error),
                            "stackTrace" | "stack_trace" => Ok(GeneratedField::StackTrace),
                            "errorCode" | "error_code" => Ok(GeneratedField::ErrorCode),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ExecClientThrow;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ExecClientThrow")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ExecClientThrow, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut id__ = None;
                let mut error__ = None;
                let mut stack_trace__ = None;
                let mut error_code__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Id => {
                            if id__.is_some() {
                                return Err(serde::de::Error::duplicate_field("id"));
                            }
                            id__ = 
                                Some(map_.next_value::<::pbjson::private::NumberDeserialize<_>>()?.0)
                            ;
                        }
                        GeneratedField::Error => {
                            if error__.is_some() {
                                return Err(serde::de::Error::duplicate_field("error"));
                            }
                            error__ = Some(map_.next_value()?);
                        }
                        GeneratedField::StackTrace => {
                            if stack_trace__.is_some() {
                                return Err(serde::de::Error::duplicate_field("stackTrace"));
                            }
                            stack_trace__ = map_.next_value()?;
                        }
                        GeneratedField::ErrorCode => {
                            if error_code__.is_some() {
                                return Err(serde::de::Error::duplicate_field("errorCode"));
                            }
                            error_code__ = map_.next_value()?;
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ExecClientThrow {
                    id: id__.unwrap_or_default(),
                    error: error__.unwrap_or_default(),
                    stack_trace: stack_trace__,
                    error_code: error_code__,
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ExecClientThrow", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ExecServerMessage {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if self.id != 0 {
            len += 1;
        }
        if !self.exec_id.is_empty() {
            len += 1;
        }
        if self.span_context.is_some() {
            len += 1;
        }
        if self.accept_hook_additional_contexts.is_some() {
            len += 1;
        }
        if self.message.is_some() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ExecServerMessage", len)?;
        if self.id != 0 {
            struct_ser.serialize_field("id", &self.id)?;
        }
        if !self.exec_id.is_empty() {
            struct_ser.serialize_field("execId", &self.exec_id)?;
        }
        if let Some(v) = self.span_context.as_ref() {
            struct_ser.serialize_field("spanContext", v)?;
        }
        if let Some(v) = self.accept_hook_additional_contexts.as_ref() {
            struct_ser.serialize_field("acceptHookAdditionalContexts", v)?;
        }
        if let Some(v) = self.message.as_ref() {
            match v {
                exec_server_message::Message::ShellArgs(v) => {
                    struct_ser.serialize_field("shellArgs", v)?;
                }
                exec_server_message::Message::WriteArgs(v) => {
                    struct_ser.serialize_field("writeArgs", v)?;
                }
                exec_server_message::Message::DeleteArgs(v) => {
                    struct_ser.serialize_field("deleteArgs", v)?;
                }
                exec_server_message::Message::GrepArgs(v) => {
                    struct_ser.serialize_field("grepArgs", v)?;
                }
                exec_server_message::Message::ReadArgs(v) => {
                    struct_ser.serialize_field("readArgs", v)?;
                }
                exec_server_message::Message::RedactedReadArgs(v) => {
                    struct_ser.serialize_field("redactedReadArgs", v)?;
                }
                exec_server_message::Message::LsArgs(v) => {
                    struct_ser.serialize_field("lsArgs", v)?;
                }
                exec_server_message::Message::DiagnosticsArgs(v) => {
                    struct_ser.serialize_field("diagnosticsArgs", v)?;
                }
                exec_server_message::Message::RequestContextArgs(v) => {
                    struct_ser.serialize_field("requestContextArgs", v)?;
                }
                exec_server_message::Message::McpArgs(v) => {
                    struct_ser.serialize_field("mcpArgs", v)?;
                }
                exec_server_message::Message::ShellStreamArgs(v) => {
                    struct_ser.serialize_field("shellStreamArgs", v)?;
                }
                exec_server_message::Message::BackgroundShellSpawnArgs(v) => {
                    struct_ser.serialize_field("backgroundShellSpawnArgs", v)?;
                }
                exec_server_message::Message::ListMcpResourcesExecArgs(v) => {
                    struct_ser.serialize_field("listMcpResourcesExecArgs", v)?;
                }
                exec_server_message::Message::ReadMcpResourceExecArgs(v) => {
                    struct_ser.serialize_field("readMcpResourceExecArgs", v)?;
                }
                exec_server_message::Message::McpStateExecArgs(v) => {
                    struct_ser.serialize_field("mcpStateExecArgs", v)?;
                }
                exec_server_message::Message::FetchArgs(v) => {
                    struct_ser.serialize_field("fetchArgs", v)?;
                }
                exec_server_message::Message::RecordScreenArgs(v) => {
                    struct_ser.serialize_field("recordScreenArgs", v)?;
                }
                exec_server_message::Message::ComputerUseArgs(v) => {
                    struct_ser.serialize_field("computerUseArgs", v)?;
                }
                exec_server_message::Message::WriteShellStdinArgs(v) => {
                    struct_ser.serialize_field("writeShellStdinArgs", v)?;
                }
                exec_server_message::Message::ExecuteHookArgs(v) => {
                    struct_ser.serialize_field("executeHookArgs", v)?;
                }
                exec_server_message::Message::SubagentArgs(v) => {
                    struct_ser.serialize_field("subagentArgs", v)?;
                }
                exec_server_message::Message::ForceBackgroundShellArgs(v) => {
                    struct_ser.serialize_field("forceBackgroundShellArgs", v)?;
                }
                exec_server_message::Message::ForceBackgroundSubagentArgs(v) => {
                    struct_ser.serialize_field("forceBackgroundSubagentArgs", v)?;
                }
                exec_server_message::Message::SubagentAwaitArgs(v) => {
                    struct_ser.serialize_field("subagentAwaitArgs", v)?;
                }
                exec_server_message::Message::SmartModeClassifierArgs(v) => {
                    struct_ser.serialize_field("smartModeClassifierArgs", v)?;
                }
                exec_server_message::Message::CanvasDiagnosticsArgs(v) => {
                    struct_ser.serialize_field("canvasDiagnosticsArgs", v)?;
                }
                exec_server_message::Message::ShellAllowlistPrecheckArgs(v) => {
                    struct_ser.serialize_field("shellAllowlistPrecheckArgs", v)?;
                }
                exec_server_message::Message::McpAllowlistPrecheckArgs(v) => {
                    struct_ser.serialize_field("mcpAllowlistPrecheckArgs", v)?;
                }
                exec_server_message::Message::WebFetchAllowlistPrecheckArgs(v) => {
                    struct_ser.serialize_field("webFetchAllowlistPrecheckArgs", v)?;
                }
                exec_server_message::Message::GitDiffRequest(v) => {
                    struct_ser.serialize_field("gitDiffRequest", v)?;
                }
                exec_server_message::Message::PiReadArgs(v) => {
                    struct_ser.serialize_field("piReadArgs", v)?;
                }
                exec_server_message::Message::PiBashArgs(v) => {
                    struct_ser.serialize_field("piBashArgs", v)?;
                }
                exec_server_message::Message::PiEditArgs(v) => {
                    struct_ser.serialize_field("piEditArgs", v)?;
                }
                exec_server_message::Message::PiWriteArgs(v) => {
                    struct_ser.serialize_field("piWriteArgs", v)?;
                }
                exec_server_message::Message::PiGrepArgs(v) => {
                    struct_ser.serialize_field("piGrepArgs", v)?;
                }
                exec_server_message::Message::PiFindArgs(v) => {
                    struct_ser.serialize_field("piFindArgs", v)?;
                }
                exec_server_message::Message::PiLsArgs(v) => {
                    struct_ser.serialize_field("piLsArgs", v)?;
                }
                exec_server_message::Message::MiniSweAgentBashArgs(v) => {
                    struct_ser.serialize_field("miniSweAgentBashArgs", v)?;
                }
                exec_server_message::Message::ConversationSearchArgs(v) => {
                    struct_ser.serialize_field("conversationSearchArgs", v)?;
                }
                exec_server_message::Message::AgentStoreConflictArgs(v) => {
                    struct_ser.serialize_field("agentStoreConflictArgs", v)?;
                }
                exec_server_message::Message::AdoptArgs(v) => {
                    struct_ser.serialize_field("adoptArgs", v)?;
                }
            }
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ExecServerMessage {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "id",
            "exec_id",
            "execId",
            "span_context",
            "spanContext",
            "accept_hook_additional_contexts",
            "acceptHookAdditionalContexts",
            "shell_args",
            "shellArgs",
            "write_args",
            "writeArgs",
            "delete_args",
            "deleteArgs",
            "grep_args",
            "grepArgs",
            "read_args",
            "readArgs",
            "redacted_read_args",
            "redactedReadArgs",
            "ls_args",
            "lsArgs",
            "diagnostics_args",
            "diagnosticsArgs",
            "request_context_args",
            "requestContextArgs",
            "mcp_args",
            "mcpArgs",
            "shell_stream_args",
            "shellStreamArgs",
            "background_shell_spawn_args",
            "backgroundShellSpawnArgs",
            "list_mcp_resources_exec_args",
            "listMcpResourcesExecArgs",
            "read_mcp_resource_exec_args",
            "readMcpResourceExecArgs",
            "mcp_state_exec_args",
            "mcpStateExecArgs",
            "fetch_args",
            "fetchArgs",
            "record_screen_args",
            "recordScreenArgs",
            "computer_use_args",
            "computerUseArgs",
            "write_shell_stdin_args",
            "writeShellStdinArgs",
            "execute_hook_args",
            "executeHookArgs",
            "subagent_args",
            "subagentArgs",
            "force_background_shell_args",
            "forceBackgroundShellArgs",
            "force_background_subagent_args",
            "forceBackgroundSubagentArgs",
            "subagent_await_args",
            "subagentAwaitArgs",
            "smart_mode_classifier_args",
            "smartModeClassifierArgs",
            "canvas_diagnostics_args",
            "canvasDiagnosticsArgs",
            "shell_allowlist_precheck_args",
            "shellAllowlistPrecheckArgs",
            "mcp_allowlist_precheck_args",
            "mcpAllowlistPrecheckArgs",
            "web_fetch_allowlist_precheck_args",
            "webFetchAllowlistPrecheckArgs",
            "git_diff_request",
            "gitDiffRequest",
            "pi_read_args",
            "piReadArgs",
            "pi_bash_args",
            "piBashArgs",
            "pi_edit_args",
            "piEditArgs",
            "pi_write_args",
            "piWriteArgs",
            "pi_grep_args",
            "piGrepArgs",
            "pi_find_args",
            "piFindArgs",
            "pi_ls_args",
            "piLsArgs",
            "mini_swe_agent_bash_args",
            "miniSweAgentBashArgs",
            "conversation_search_args",
            "conversationSearchArgs",
            "agent_store_conflict_args",
            "agentStoreConflictArgs",
            "adopt_args",
            "adoptArgs",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Id,
            ExecId,
            SpanContext,
            AcceptHookAdditionalContexts,
            ShellArgs,
            WriteArgs,
            DeleteArgs,
            GrepArgs,
            ReadArgs,
            RedactedReadArgs,
            LsArgs,
            DiagnosticsArgs,
            RequestContextArgs,
            McpArgs,
            ShellStreamArgs,
            BackgroundShellSpawnArgs,
            ListMcpResourcesExecArgs,
            ReadMcpResourceExecArgs,
            McpStateExecArgs,
            FetchArgs,
            RecordScreenArgs,
            ComputerUseArgs,
            WriteShellStdinArgs,
            ExecuteHookArgs,
            SubagentArgs,
            ForceBackgroundShellArgs,
            ForceBackgroundSubagentArgs,
            SubagentAwaitArgs,
            SmartModeClassifierArgs,
            CanvasDiagnosticsArgs,
            ShellAllowlistPrecheckArgs,
            McpAllowlistPrecheckArgs,
            WebFetchAllowlistPrecheckArgs,
            GitDiffRequest,
            PiReadArgs,
            PiBashArgs,
            PiEditArgs,
            PiWriteArgs,
            PiGrepArgs,
            PiFindArgs,
            PiLsArgs,
            MiniSweAgentBashArgs,
            ConversationSearchArgs,
            AgentStoreConflictArgs,
            AdoptArgs,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "id" => Ok(GeneratedField::Id),
                            "execId" | "exec_id" => Ok(GeneratedField::ExecId),
                            "spanContext" | "span_context" => Ok(GeneratedField::SpanContext),
                            "acceptHookAdditionalContexts" | "accept_hook_additional_contexts" => Ok(GeneratedField::AcceptHookAdditionalContexts),
                            "shellArgs" | "shell_args" => Ok(GeneratedField::ShellArgs),
                            "writeArgs" | "write_args" => Ok(GeneratedField::WriteArgs),
                            "deleteArgs" | "delete_args" => Ok(GeneratedField::DeleteArgs),
                            "grepArgs" | "grep_args" => Ok(GeneratedField::GrepArgs),
                            "readArgs" | "read_args" => Ok(GeneratedField::ReadArgs),
                            "redactedReadArgs" | "redacted_read_args" => Ok(GeneratedField::RedactedReadArgs),
                            "lsArgs" | "ls_args" => Ok(GeneratedField::LsArgs),
                            "diagnosticsArgs" | "diagnostics_args" => Ok(GeneratedField::DiagnosticsArgs),
                            "requestContextArgs" | "request_context_args" => Ok(GeneratedField::RequestContextArgs),
                            "mcpArgs" | "mcp_args" => Ok(GeneratedField::McpArgs),
                            "shellStreamArgs" | "shell_stream_args" => Ok(GeneratedField::ShellStreamArgs),
                            "backgroundShellSpawnArgs" | "background_shell_spawn_args" => Ok(GeneratedField::BackgroundShellSpawnArgs),
                            "listMcpResourcesExecArgs" | "list_mcp_resources_exec_args" => Ok(GeneratedField::ListMcpResourcesExecArgs),
                            "readMcpResourceExecArgs" | "read_mcp_resource_exec_args" => Ok(GeneratedField::ReadMcpResourceExecArgs),
                            "mcpStateExecArgs" | "mcp_state_exec_args" => Ok(GeneratedField::McpStateExecArgs),
                            "fetchArgs" | "fetch_args" => Ok(GeneratedField::FetchArgs),
                            "recordScreenArgs" | "record_screen_args" => Ok(GeneratedField::RecordScreenArgs),
                            "computerUseArgs" | "computer_use_args" => Ok(GeneratedField::ComputerUseArgs),
                            "writeShellStdinArgs" | "write_shell_stdin_args" => Ok(GeneratedField::WriteShellStdinArgs),
                            "executeHookArgs" | "execute_hook_args" => Ok(GeneratedField::ExecuteHookArgs),
                            "subagentArgs" | "subagent_args" => Ok(GeneratedField::SubagentArgs),
                            "forceBackgroundShellArgs" | "force_background_shell_args" => Ok(GeneratedField::ForceBackgroundShellArgs),
                            "forceBackgroundSubagentArgs" | "force_background_subagent_args" => Ok(GeneratedField::ForceBackgroundSubagentArgs),
                            "subagentAwaitArgs" | "subagent_await_args" => Ok(GeneratedField::SubagentAwaitArgs),
                            "smartModeClassifierArgs" | "smart_mode_classifier_args" => Ok(GeneratedField::SmartModeClassifierArgs),
                            "canvasDiagnosticsArgs" | "canvas_diagnostics_args" => Ok(GeneratedField::CanvasDiagnosticsArgs),
                            "shellAllowlistPrecheckArgs" | "shell_allowlist_precheck_args" => Ok(GeneratedField::ShellAllowlistPrecheckArgs),
                            "mcpAllowlistPrecheckArgs" | "mcp_allowlist_precheck_args" => Ok(GeneratedField::McpAllowlistPrecheckArgs),
                            "webFetchAllowlistPrecheckArgs" | "web_fetch_allowlist_precheck_args" => Ok(GeneratedField::WebFetchAllowlistPrecheckArgs),
                            "gitDiffRequest" | "git_diff_request" => Ok(GeneratedField::GitDiffRequest),
                            "piReadArgs" | "pi_read_args" => Ok(GeneratedField::PiReadArgs),
                            "piBashArgs" | "pi_bash_args" => Ok(GeneratedField::PiBashArgs),
                            "piEditArgs" | "pi_edit_args" => Ok(GeneratedField::PiEditArgs),
                            "piWriteArgs" | "pi_write_args" => Ok(GeneratedField::PiWriteArgs),
                            "piGrepArgs" | "pi_grep_args" => Ok(GeneratedField::PiGrepArgs),
                            "piFindArgs" | "pi_find_args" => Ok(GeneratedField::PiFindArgs),
                            "piLsArgs" | "pi_ls_args" => Ok(GeneratedField::PiLsArgs),
                            "miniSweAgentBashArgs" | "mini_swe_agent_bash_args" => Ok(GeneratedField::MiniSweAgentBashArgs),
                            "conversationSearchArgs" | "conversation_search_args" => Ok(GeneratedField::ConversationSearchArgs),
                            "agentStoreConflictArgs" | "agent_store_conflict_args" => Ok(GeneratedField::AgentStoreConflictArgs),
                            "adoptArgs" | "adopt_args" => Ok(GeneratedField::AdoptArgs),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ExecServerMessage;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ExecServerMessage")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ExecServerMessage, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut id__ = None;
                let mut exec_id__ = None;
                let mut span_context__ = None;
                let mut accept_hook_additional_contexts__ = None;
                let mut message__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Id => {
                            if id__.is_some() {
                                return Err(serde::de::Error::duplicate_field("id"));
                            }
                            id__ = 
                                Some(map_.next_value::<::pbjson::private::NumberDeserialize<_>>()?.0)
                            ;
                        }
                        GeneratedField::ExecId => {
                            if exec_id__.is_some() {
                                return Err(serde::de::Error::duplicate_field("execId"));
                            }
                            exec_id__ = Some(map_.next_value()?);
                        }
                        GeneratedField::SpanContext => {
                            if span_context__.is_some() {
                                return Err(serde::de::Error::duplicate_field("spanContext"));
                            }
                            span_context__ = map_.next_value()?;
                        }
                        GeneratedField::AcceptHookAdditionalContexts => {
                            if accept_hook_additional_contexts__.is_some() {
                                return Err(serde::de::Error::duplicate_field("acceptHookAdditionalContexts"));
                            }
                            accept_hook_additional_contexts__ = map_.next_value()?;
                        }
                        GeneratedField::ShellArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("shellArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::ShellArgs)
;
                        }
                        GeneratedField::WriteArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("writeArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::WriteArgs)
;
                        }
                        GeneratedField::DeleteArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("deleteArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::DeleteArgs)
;
                        }
                        GeneratedField::GrepArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("grepArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::GrepArgs)
;
                        }
                        GeneratedField::ReadArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("readArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::ReadArgs)
;
                        }
                        GeneratedField::RedactedReadArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("redactedReadArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::RedactedReadArgs)
;
                        }
                        GeneratedField::LsArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("lsArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::LsArgs)
;
                        }
                        GeneratedField::DiagnosticsArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("diagnosticsArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::DiagnosticsArgs)
;
                        }
                        GeneratedField::RequestContextArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("requestContextArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::RequestContextArgs)
;
                        }
                        GeneratedField::McpArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("mcpArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::McpArgs)
;
                        }
                        GeneratedField::ShellStreamArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("shellStreamArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::ShellStreamArgs)
;
                        }
                        GeneratedField::BackgroundShellSpawnArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("backgroundShellSpawnArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::BackgroundShellSpawnArgs)
;
                        }
                        GeneratedField::ListMcpResourcesExecArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("listMcpResourcesExecArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::ListMcpResourcesExecArgs)
;
                        }
                        GeneratedField::ReadMcpResourceExecArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("readMcpResourceExecArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::ReadMcpResourceExecArgs)
;
                        }
                        GeneratedField::McpStateExecArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("mcpStateExecArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::McpStateExecArgs)
;
                        }
                        GeneratedField::FetchArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("fetchArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::FetchArgs)
;
                        }
                        GeneratedField::RecordScreenArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("recordScreenArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::RecordScreenArgs)
;
                        }
                        GeneratedField::ComputerUseArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("computerUseArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::ComputerUseArgs)
;
                        }
                        GeneratedField::WriteShellStdinArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("writeShellStdinArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::WriteShellStdinArgs)
;
                        }
                        GeneratedField::ExecuteHookArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("executeHookArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::ExecuteHookArgs)
;
                        }
                        GeneratedField::SubagentArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("subagentArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::SubagentArgs)
;
                        }
                        GeneratedField::ForceBackgroundShellArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("forceBackgroundShellArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::ForceBackgroundShellArgs)
;
                        }
                        GeneratedField::ForceBackgroundSubagentArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("forceBackgroundSubagentArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::ForceBackgroundSubagentArgs)
;
                        }
                        GeneratedField::SubagentAwaitArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("subagentAwaitArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::SubagentAwaitArgs)
;
                        }
                        GeneratedField::SmartModeClassifierArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("smartModeClassifierArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::SmartModeClassifierArgs)
;
                        }
                        GeneratedField::CanvasDiagnosticsArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("canvasDiagnosticsArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::CanvasDiagnosticsArgs)
;
                        }
                        GeneratedField::ShellAllowlistPrecheckArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("shellAllowlistPrecheckArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::ShellAllowlistPrecheckArgs)
;
                        }
                        GeneratedField::McpAllowlistPrecheckArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("mcpAllowlistPrecheckArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::McpAllowlistPrecheckArgs)
;
                        }
                        GeneratedField::WebFetchAllowlistPrecheckArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("webFetchAllowlistPrecheckArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::WebFetchAllowlistPrecheckArgs)
;
                        }
                        GeneratedField::GitDiffRequest => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("gitDiffRequest"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::GitDiffRequest)
;
                        }
                        GeneratedField::PiReadArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piReadArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::PiReadArgs)
;
                        }
                        GeneratedField::PiBashArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piBashArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::PiBashArgs)
;
                        }
                        GeneratedField::PiEditArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piEditArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::PiEditArgs)
;
                        }
                        GeneratedField::PiWriteArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piWriteArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::PiWriteArgs)
;
                        }
                        GeneratedField::PiGrepArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piGrepArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::PiGrepArgs)
;
                        }
                        GeneratedField::PiFindArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piFindArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::PiFindArgs)
;
                        }
                        GeneratedField::PiLsArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("piLsArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::PiLsArgs)
;
                        }
                        GeneratedField::MiniSweAgentBashArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("miniSweAgentBashArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::MiniSweAgentBashArgs)
;
                        }
                        GeneratedField::ConversationSearchArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("conversationSearchArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::ConversationSearchArgs)
;
                        }
                        GeneratedField::AgentStoreConflictArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("agentStoreConflictArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::AgentStoreConflictArgs)
;
                        }
                        GeneratedField::AdoptArgs => {
                            if message__.is_some() {
                                return Err(serde::de::Error::duplicate_field("adoptArgs"));
                            }
                            message__ = map_.next_value::<::std::option::Option<_>>()?.map(exec_server_message::Message::AdoptArgs)
;
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ExecServerMessage {
                    id: id__.unwrap_or_default(),
                    exec_id: exec_id__.unwrap_or_default(),
                    span_context: span_context__,
                    accept_hook_additional_contexts: accept_hook_additional_contexts__,
                    message: message__,
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ExecServerMessage", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ReadArgs {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.path.is_empty() {
            len += 1;
        }
        if !self.tool_call_id.is_empty() {
            len += 1;
        }
        if self.offset.is_some() {
            len += 1;
        }
        if self.limit.is_some() {
            len += 1;
        }
        if self.encoding_hint.is_some() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ReadArgs", len)?;
        if !self.path.is_empty() {
            struct_ser.serialize_field("path", &self.path)?;
        }
        if !self.tool_call_id.is_empty() {
            struct_ser.serialize_field("toolCallId", &self.tool_call_id)?;
        }
        if let Some(v) = self.offset.as_ref() {
            struct_ser.serialize_field("offset", v)?;
        }
        if let Some(v) = self.limit.as_ref() {
            struct_ser.serialize_field("limit", v)?;
        }
        if let Some(v) = self.encoding_hint.as_ref() {
            struct_ser.serialize_field("encodingHint", v)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ReadArgs {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "path",
            "tool_call_id",
            "toolCallId",
            "offset",
            "limit",
            "encoding_hint",
            "encodingHint",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Path,
            ToolCallId,
            Offset,
            Limit,
            EncodingHint,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "path" => Ok(GeneratedField::Path),
                            "toolCallId" | "tool_call_id" => Ok(GeneratedField::ToolCallId),
                            "offset" => Ok(GeneratedField::Offset),
                            "limit" => Ok(GeneratedField::Limit),
                            "encodingHint" | "encoding_hint" => Ok(GeneratedField::EncodingHint),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ReadArgs;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ReadArgs")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ReadArgs, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut path__ = None;
                let mut tool_call_id__ = None;
                let mut offset__ = None;
                let mut limit__ = None;
                let mut encoding_hint__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Path => {
                            if path__.is_some() {
                                return Err(serde::de::Error::duplicate_field("path"));
                            }
                            path__ = Some(map_.next_value()?);
                        }
                        GeneratedField::ToolCallId => {
                            if tool_call_id__.is_some() {
                                return Err(serde::de::Error::duplicate_field("toolCallId"));
                            }
                            tool_call_id__ = Some(map_.next_value()?);
                        }
                        GeneratedField::Offset => {
                            if offset__.is_some() {
                                return Err(serde::de::Error::duplicate_field("offset"));
                            }
                            offset__ = 
                                map_.next_value::<::std::option::Option<::pbjson::private::NumberDeserialize<_>>>()?.map(|x| x.0)
                            ;
                        }
                        GeneratedField::Limit => {
                            if limit__.is_some() {
                                return Err(serde::de::Error::duplicate_field("limit"));
                            }
                            limit__ = 
                                map_.next_value::<::std::option::Option<::pbjson::private::NumberDeserialize<_>>>()?.map(|x| x.0)
                            ;
                        }
                        GeneratedField::EncodingHint => {
                            if encoding_hint__.is_some() {
                                return Err(serde::de::Error::duplicate_field("encodingHint"));
                            }
                            encoding_hint__ = map_.next_value()?;
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ReadArgs {
                    path: path__.unwrap_or_default(),
                    tool_call_id: tool_call_id__.unwrap_or_default(),
                    offset: offset__,
                    limit: limit__,
                    encoding_hint: encoding_hint__,
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ReadArgs", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ReadError {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.path.is_empty() {
            len += 1;
        }
        if !self.error.is_empty() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ReadError", len)?;
        if !self.path.is_empty() {
            struct_ser.serialize_field("path", &self.path)?;
        }
        if !self.error.is_empty() {
            struct_ser.serialize_field("error", &self.error)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ReadError {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "path",
            "error",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Path,
            Error,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "path" => Ok(GeneratedField::Path),
                            "error" => Ok(GeneratedField::Error),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ReadError;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ReadError")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ReadError, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut path__ = None;
                let mut error__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Path => {
                            if path__.is_some() {
                                return Err(serde::de::Error::duplicate_field("path"));
                            }
                            path__ = Some(map_.next_value()?);
                        }
                        GeneratedField::Error => {
                            if error__.is_some() {
                                return Err(serde::de::Error::duplicate_field("error"));
                            }
                            error__ = Some(map_.next_value()?);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ReadError {
                    path: path__.unwrap_or_default(),
                    error: error__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ReadError", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ReadFileNotFound {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.path.is_empty() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ReadFileNotFound", len)?;
        if !self.path.is_empty() {
            struct_ser.serialize_field("path", &self.path)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ReadFileNotFound {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "path",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Path,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "path" => Ok(GeneratedField::Path),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ReadFileNotFound;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ReadFileNotFound")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ReadFileNotFound, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut path__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Path => {
                            if path__.is_some() {
                                return Err(serde::de::Error::duplicate_field("path"));
                            }
                            path__ = Some(map_.next_value()?);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ReadFileNotFound {
                    path: path__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ReadFileNotFound", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ReadInvalidFile {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.path.is_empty() {
            len += 1;
        }
        if !self.reason.is_empty() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ReadInvalidFile", len)?;
        if !self.path.is_empty() {
            struct_ser.serialize_field("path", &self.path)?;
        }
        if !self.reason.is_empty() {
            struct_ser.serialize_field("reason", &self.reason)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ReadInvalidFile {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "path",
            "reason",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Path,
            Reason,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "path" => Ok(GeneratedField::Path),
                            "reason" => Ok(GeneratedField::Reason),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ReadInvalidFile;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ReadInvalidFile")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ReadInvalidFile, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut path__ = None;
                let mut reason__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Path => {
                            if path__.is_some() {
                                return Err(serde::de::Error::duplicate_field("path"));
                            }
                            path__ = Some(map_.next_value()?);
                        }
                        GeneratedField::Reason => {
                            if reason__.is_some() {
                                return Err(serde::de::Error::duplicate_field("reason"));
                            }
                            reason__ = Some(map_.next_value()?);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ReadInvalidFile {
                    path: path__.unwrap_or_default(),
                    reason: reason__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ReadInvalidFile", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ReadPermissionDenied {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.path.is_empty() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ReadPermissionDenied", len)?;
        if !self.path.is_empty() {
            struct_ser.serialize_field("path", &self.path)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ReadPermissionDenied {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "path",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Path,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "path" => Ok(GeneratedField::Path),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ReadPermissionDenied;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ReadPermissionDenied")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ReadPermissionDenied, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut path__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Path => {
                            if path__.is_some() {
                                return Err(serde::de::Error::duplicate_field("path"));
                            }
                            path__ = Some(map_.next_value()?);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ReadPermissionDenied {
                    path: path__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ReadPermissionDenied", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ReadRejected {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.path.is_empty() {
            len += 1;
        }
        if !self.reason.is_empty() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ReadRejected", len)?;
        if !self.path.is_empty() {
            struct_ser.serialize_field("path", &self.path)?;
        }
        if !self.reason.is_empty() {
            struct_ser.serialize_field("reason", &self.reason)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ReadRejected {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "path",
            "reason",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Path,
            Reason,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "path" => Ok(GeneratedField::Path),
                            "reason" => Ok(GeneratedField::Reason),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ReadRejected;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ReadRejected")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ReadRejected, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut path__ = None;
                let mut reason__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Path => {
                            if path__.is_some() {
                                return Err(serde::de::Error::duplicate_field("path"));
                            }
                            path__ = Some(map_.next_value()?);
                        }
                        GeneratedField::Reason => {
                            if reason__.is_some() {
                                return Err(serde::de::Error::duplicate_field("reason"));
                            }
                            reason__ = Some(map_.next_value()?);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ReadRejected {
                    path: path__.unwrap_or_default(),
                    reason: reason__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ReadRejected", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ReadResult {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if self.result.is_some() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ReadResult", len)?;
        if let Some(v) = self.result.as_ref() {
            match v {
                read_result::Result::Success(v) => {
                    struct_ser.serialize_field("success", v)?;
                }
                read_result::Result::Error(v) => {
                    struct_ser.serialize_field("error", v)?;
                }
                read_result::Result::Rejected(v) => {
                    struct_ser.serialize_field("rejected", v)?;
                }
                read_result::Result::FileNotFound(v) => {
                    struct_ser.serialize_field("fileNotFound", v)?;
                }
                read_result::Result::PermissionDenied(v) => {
                    struct_ser.serialize_field("permissionDenied", v)?;
                }
                read_result::Result::InvalidFile(v) => {
                    struct_ser.serialize_field("invalidFile", v)?;
                }
            }
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ReadResult {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "success",
            "error",
            "rejected",
            "file_not_found",
            "fileNotFound",
            "permission_denied",
            "permissionDenied",
            "invalid_file",
            "invalidFile",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Success,
            Error,
            Rejected,
            FileNotFound,
            PermissionDenied,
            InvalidFile,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "success" => Ok(GeneratedField::Success),
                            "error" => Ok(GeneratedField::Error),
                            "rejected" => Ok(GeneratedField::Rejected),
                            "fileNotFound" | "file_not_found" => Ok(GeneratedField::FileNotFound),
                            "permissionDenied" | "permission_denied" => Ok(GeneratedField::PermissionDenied),
                            "invalidFile" | "invalid_file" => Ok(GeneratedField::InvalidFile),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ReadResult;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ReadResult")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ReadResult, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut result__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Success => {
                            if result__.is_some() {
                                return Err(serde::de::Error::duplicate_field("success"));
                            }
                            result__ = map_.next_value::<::std::option::Option<_>>()?.map(read_result::Result::Success)
;
                        }
                        GeneratedField::Error => {
                            if result__.is_some() {
                                return Err(serde::de::Error::duplicate_field("error"));
                            }
                            result__ = map_.next_value::<::std::option::Option<_>>()?.map(read_result::Result::Error)
;
                        }
                        GeneratedField::Rejected => {
                            if result__.is_some() {
                                return Err(serde::de::Error::duplicate_field("rejected"));
                            }
                            result__ = map_.next_value::<::std::option::Option<_>>()?.map(read_result::Result::Rejected)
;
                        }
                        GeneratedField::FileNotFound => {
                            if result__.is_some() {
                                return Err(serde::de::Error::duplicate_field("fileNotFound"));
                            }
                            result__ = map_.next_value::<::std::option::Option<_>>()?.map(read_result::Result::FileNotFound)
;
                        }
                        GeneratedField::PermissionDenied => {
                            if result__.is_some() {
                                return Err(serde::de::Error::duplicate_field("permissionDenied"));
                            }
                            result__ = map_.next_value::<::std::option::Option<_>>()?.map(read_result::Result::PermissionDenied)
;
                        }
                        GeneratedField::InvalidFile => {
                            if result__.is_some() {
                                return Err(serde::de::Error::duplicate_field("invalidFile"));
                            }
                            result__ = map_.next_value::<::std::option::Option<_>>()?.map(read_result::Result::InvalidFile)
;
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ReadResult {
                    result: result__,
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ReadResult", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ReadSuccess {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.path.is_empty() {
            len += 1;
        }
        if self.total_lines != 0 {
            len += 1;
        }
        if self.file_size != 0 {
            len += 1;
        }
        if self.truncated {
            len += 1;
        }
        if self.output_blob_id.is_some() {
            len += 1;
        }
        if self.range_applied {
            len += 1;
        }
        if self.output.is_some() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ReadSuccess", len)?;
        if !self.path.is_empty() {
            struct_ser.serialize_field("path", &self.path)?;
        }
        if self.total_lines != 0 {
            struct_ser.serialize_field("totalLines", &self.total_lines)?;
        }
        if self.file_size != 0 {
            #[allow(clippy::needless_borrow)]
            #[allow(clippy::needless_borrows_for_generic_args)]
            struct_ser.serialize_field("fileSize", ToString::to_string(&self.file_size).as_str())?;
        }
        if self.truncated {
            struct_ser.serialize_field("truncated", &self.truncated)?;
        }
        if let Some(v) = self.output_blob_id.as_ref() {
            #[allow(clippy::needless_borrow)]
            #[allow(clippy::needless_borrows_for_generic_args)]
            struct_ser.serialize_field("outputBlobId", pbjson::private::base64::encode(&v).as_str())?;
        }
        if self.range_applied {
            struct_ser.serialize_field("rangeApplied", &self.range_applied)?;
        }
        if let Some(v) = self.output.as_ref() {
            match v {
                read_success::Output::Content(v) => {
                    struct_ser.serialize_field("content", v)?;
                }
                read_success::Output::Data(v) => {
                    #[allow(clippy::needless_borrow)]
                    #[allow(clippy::needless_borrows_for_generic_args)]
                    struct_ser.serialize_field("data", pbjson::private::base64::encode(&v).as_str())?;
                }
            }
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ReadSuccess {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "path",
            "total_lines",
            "totalLines",
            "file_size",
            "fileSize",
            "truncated",
            "output_blob_id",
            "outputBlobId",
            "range_applied",
            "rangeApplied",
            "content",
            "data",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Path,
            TotalLines,
            FileSize,
            Truncated,
            OutputBlobId,
            RangeApplied,
            Content,
            Data,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "path" => Ok(GeneratedField::Path),
                            "totalLines" | "total_lines" => Ok(GeneratedField::TotalLines),
                            "fileSize" | "file_size" => Ok(GeneratedField::FileSize),
                            "truncated" => Ok(GeneratedField::Truncated),
                            "outputBlobId" | "output_blob_id" => Ok(GeneratedField::OutputBlobId),
                            "rangeApplied" | "range_applied" => Ok(GeneratedField::RangeApplied),
                            "content" => Ok(GeneratedField::Content),
                            "data" => Ok(GeneratedField::Data),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ReadSuccess;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ReadSuccess")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ReadSuccess, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut path__ = None;
                let mut total_lines__ = None;
                let mut file_size__ = None;
                let mut truncated__ = None;
                let mut output_blob_id__ = None;
                let mut range_applied__ = None;
                let mut output__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Path => {
                            if path__.is_some() {
                                return Err(serde::de::Error::duplicate_field("path"));
                            }
                            path__ = Some(map_.next_value()?);
                        }
                        GeneratedField::TotalLines => {
                            if total_lines__.is_some() {
                                return Err(serde::de::Error::duplicate_field("totalLines"));
                            }
                            total_lines__ = 
                                Some(map_.next_value::<::pbjson::private::NumberDeserialize<_>>()?.0)
                            ;
                        }
                        GeneratedField::FileSize => {
                            if file_size__.is_some() {
                                return Err(serde::de::Error::duplicate_field("fileSize"));
                            }
                            file_size__ = 
                                Some(map_.next_value::<::pbjson::private::NumberDeserialize<_>>()?.0)
                            ;
                        }
                        GeneratedField::Truncated => {
                            if truncated__.is_some() {
                                return Err(serde::de::Error::duplicate_field("truncated"));
                            }
                            truncated__ = Some(map_.next_value()?);
                        }
                        GeneratedField::OutputBlobId => {
                            if output_blob_id__.is_some() {
                                return Err(serde::de::Error::duplicate_field("outputBlobId"));
                            }
                            output_blob_id__ = 
                                map_.next_value::<::std::option::Option<::pbjson::private::BytesDeserialize<_>>>()?.map(|x| x.0)
                            ;
                        }
                        GeneratedField::RangeApplied => {
                            if range_applied__.is_some() {
                                return Err(serde::de::Error::duplicate_field("rangeApplied"));
                            }
                            range_applied__ = Some(map_.next_value()?);
                        }
                        GeneratedField::Content => {
                            if output__.is_some() {
                                return Err(serde::de::Error::duplicate_field("content"));
                            }
                            output__ = map_.next_value::<::std::option::Option<_>>()?.map(read_success::Output::Content);
                        }
                        GeneratedField::Data => {
                            if output__.is_some() {
                                return Err(serde::de::Error::duplicate_field("data"));
                            }
                            output__ = map_.next_value::<::std::option::Option<::pbjson::private::BytesDeserialize<_>>>()?.map(|x| read_success::Output::Data(x.0));
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ReadSuccess {
                    path: path__.unwrap_or_default(),
                    total_lines: total_lines__.unwrap_or_default(),
                    file_size: file_size__.unwrap_or_default(),
                    truncated: truncated__.unwrap_or_default(),
                    output_blob_id: output_blob_id__,
                    range_applied: range_applied__.unwrap_or_default(),
                    output: output__,
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ReadSuccess", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ShellAbortReason {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let variant = match self {
            Self::Unspecified => "SHELL_ABORT_REASON_UNSPECIFIED",
            Self::UserAbort => "SHELL_ABORT_REASON_USER_ABORT",
            Self::Timeout => "SHELL_ABORT_REASON_TIMEOUT",
        };
        serializer.serialize_str(variant)
    }
}
impl<'de> serde::Deserialize<'de> for ShellAbortReason {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "SHELL_ABORT_REASON_UNSPECIFIED",
            "SHELL_ABORT_REASON_USER_ABORT",
            "SHELL_ABORT_REASON_TIMEOUT",
        ];

        struct GeneratedVisitor;

        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellAbortReason;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(formatter, "expected one of: {:?}", &FIELDS)
            }

            fn visit_i64<E>(self, v: i64) -> std::result::Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                i32::try_from(v)
                    .ok()
                    .and_then(|x| x.try_into().ok())
                    .ok_or_else(|| {
                        serde::de::Error::invalid_value(serde::de::Unexpected::Signed(v), &self)
                    })
            }

            fn visit_u64<E>(self, v: u64) -> std::result::Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                i32::try_from(v)
                    .ok()
                    .and_then(|x| x.try_into().ok())
                    .ok_or_else(|| {
                        serde::de::Error::invalid_value(serde::de::Unexpected::Unsigned(v), &self)
                    })
            }

            fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                match value {
                    "SHELL_ABORT_REASON_UNSPECIFIED" => Ok(ShellAbortReason::Unspecified),
                    "SHELL_ABORT_REASON_USER_ABORT" => Ok(ShellAbortReason::UserAbort),
                    "SHELL_ABORT_REASON_TIMEOUT" => Ok(ShellAbortReason::Timeout),
                    _ => Err(serde::de::Error::unknown_variant(value, FIELDS)),
                }
            }
        }
        deserializer.deserialize_any(GeneratedVisitor)
    }
}
impl serde::Serialize for ShellArgs {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.command.is_empty() {
            len += 1;
        }
        if !self.working_directory.is_empty() {
            len += 1;
        }
        if self.timeout != 0 {
            len += 1;
        }
        if !self.tool_call_id.is_empty() {
            len += 1;
        }
        if !self.simple_commands.is_empty() {
            len += 1;
        }
        if self.has_input_redirect {
            len += 1;
        }
        if self.has_output_redirect {
            len += 1;
        }
        if self.parsing_result.is_some() {
            len += 1;
        }
        if self.requested_sandbox_policy.is_some() {
            len += 1;
        }
        if self.file_output_threshold_bytes.is_some() {
            len += 1;
        }
        if self.is_background {
            len += 1;
        }
        if self.skip_approval {
            len += 1;
        }
        if self.timeout_behavior != 0 {
            len += 1;
        }
        if self.hard_timeout.is_some() {
            len += 1;
        }
        if self.description.is_some() {
            len += 1;
        }
        if self.classifier_result.is_some() {
            len += 1;
        }
        if self.close_stdin {
            len += 1;
        }
        if self.output_notification.is_some() {
            len += 1;
        }
        if self.smart_mode_approval.is_some() {
            len += 1;
        }
        if self.hook_approval_requirement.is_some() {
            len += 1;
        }
        if self.conversation_id.is_some() {
            len += 1;
        }
        if !self.admin_command_denylist.is_empty() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ShellArgs", len)?;
        if !self.command.is_empty() {
            struct_ser.serialize_field("command", &self.command)?;
        }
        if !self.working_directory.is_empty() {
            struct_ser.serialize_field("workingDirectory", &self.working_directory)?;
        }
        if self.timeout != 0 {
            struct_ser.serialize_field("timeout", &self.timeout)?;
        }
        if !self.tool_call_id.is_empty() {
            struct_ser.serialize_field("toolCallId", &self.tool_call_id)?;
        }
        if !self.simple_commands.is_empty() {
            struct_ser.serialize_field("simpleCommands", &self.simple_commands)?;
        }
        if self.has_input_redirect {
            struct_ser.serialize_field("hasInputRedirect", &self.has_input_redirect)?;
        }
        if self.has_output_redirect {
            struct_ser.serialize_field("hasOutputRedirect", &self.has_output_redirect)?;
        }
        if let Some(v) = self.parsing_result.as_ref() {
            struct_ser.serialize_field("parsingResult", v)?;
        }
        if let Some(v) = self.requested_sandbox_policy.as_ref() {
            struct_ser.serialize_field("requestedSandboxPolicy", v)?;
        }
        if let Some(v) = self.file_output_threshold_bytes.as_ref() {
            #[allow(clippy::needless_borrow)]
            #[allow(clippy::needless_borrows_for_generic_args)]
            struct_ser.serialize_field("fileOutputThresholdBytes", ToString::to_string(&v).as_str())?;
        }
        if self.is_background {
            struct_ser.serialize_field("isBackground", &self.is_background)?;
        }
        if self.skip_approval {
            struct_ser.serialize_field("skipApproval", &self.skip_approval)?;
        }
        if self.timeout_behavior != 0 {
            let v = TimeoutBehavior::try_from(self.timeout_behavior)
                .map_err(|_| serde::ser::Error::custom(format!("Invalid variant {}", self.timeout_behavior)))?;
            struct_ser.serialize_field("timeoutBehavior", &v)?;
        }
        if let Some(v) = self.hard_timeout.as_ref() {
            struct_ser.serialize_field("hardTimeout", v)?;
        }
        if let Some(v) = self.description.as_ref() {
            struct_ser.serialize_field("description", v)?;
        }
        if let Some(v) = self.classifier_result.as_ref() {
            struct_ser.serialize_field("classifierResult", v)?;
        }
        if self.close_stdin {
            struct_ser.serialize_field("closeStdin", &self.close_stdin)?;
        }
        if let Some(v) = self.output_notification.as_ref() {
            struct_ser.serialize_field("outputNotification", v)?;
        }
        if let Some(v) = self.smart_mode_approval.as_ref() {
            struct_ser.serialize_field("smartModeApproval", v)?;
        }
        if let Some(v) = self.hook_approval_requirement.as_ref() {
            struct_ser.serialize_field("hookApprovalRequirement", v)?;
        }
        if let Some(v) = self.conversation_id.as_ref() {
            struct_ser.serialize_field("conversationId", v)?;
        }
        if !self.admin_command_denylist.is_empty() {
            struct_ser.serialize_field("adminCommandDenylist", &self.admin_command_denylist)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ShellArgs {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "command",
            "working_directory",
            "workingDirectory",
            "timeout",
            "tool_call_id",
            "toolCallId",
            "simple_commands",
            "simpleCommands",
            "has_input_redirect",
            "hasInputRedirect",
            "has_output_redirect",
            "hasOutputRedirect",
            "parsing_result",
            "parsingResult",
            "requested_sandbox_policy",
            "requestedSandboxPolicy",
            "file_output_threshold_bytes",
            "fileOutputThresholdBytes",
            "is_background",
            "isBackground",
            "skip_approval",
            "skipApproval",
            "timeout_behavior",
            "timeoutBehavior",
            "hard_timeout",
            "hardTimeout",
            "description",
            "classifier_result",
            "classifierResult",
            "close_stdin",
            "closeStdin",
            "output_notification",
            "outputNotification",
            "smart_mode_approval",
            "smartModeApproval",
            "hook_approval_requirement",
            "hookApprovalRequirement",
            "conversation_id",
            "conversationId",
            "admin_command_denylist",
            "adminCommandDenylist",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Command,
            WorkingDirectory,
            Timeout,
            ToolCallId,
            SimpleCommands,
            HasInputRedirect,
            HasOutputRedirect,
            ParsingResult,
            RequestedSandboxPolicy,
            FileOutputThresholdBytes,
            IsBackground,
            SkipApproval,
            TimeoutBehavior,
            HardTimeout,
            Description,
            ClassifierResult,
            CloseStdin,
            OutputNotification,
            SmartModeApproval,
            HookApprovalRequirement,
            ConversationId,
            AdminCommandDenylist,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "command" => Ok(GeneratedField::Command),
                            "workingDirectory" | "working_directory" => Ok(GeneratedField::WorkingDirectory),
                            "timeout" => Ok(GeneratedField::Timeout),
                            "toolCallId" | "tool_call_id" => Ok(GeneratedField::ToolCallId),
                            "simpleCommands" | "simple_commands" => Ok(GeneratedField::SimpleCommands),
                            "hasInputRedirect" | "has_input_redirect" => Ok(GeneratedField::HasInputRedirect),
                            "hasOutputRedirect" | "has_output_redirect" => Ok(GeneratedField::HasOutputRedirect),
                            "parsingResult" | "parsing_result" => Ok(GeneratedField::ParsingResult),
                            "requestedSandboxPolicy" | "requested_sandbox_policy" => Ok(GeneratedField::RequestedSandboxPolicy),
                            "fileOutputThresholdBytes" | "file_output_threshold_bytes" => Ok(GeneratedField::FileOutputThresholdBytes),
                            "isBackground" | "is_background" => Ok(GeneratedField::IsBackground),
                            "skipApproval" | "skip_approval" => Ok(GeneratedField::SkipApproval),
                            "timeoutBehavior" | "timeout_behavior" => Ok(GeneratedField::TimeoutBehavior),
                            "hardTimeout" | "hard_timeout" => Ok(GeneratedField::HardTimeout),
                            "description" => Ok(GeneratedField::Description),
                            "classifierResult" | "classifier_result" => Ok(GeneratedField::ClassifierResult),
                            "closeStdin" | "close_stdin" => Ok(GeneratedField::CloseStdin),
                            "outputNotification" | "output_notification" => Ok(GeneratedField::OutputNotification),
                            "smartModeApproval" | "smart_mode_approval" => Ok(GeneratedField::SmartModeApproval),
                            "hookApprovalRequirement" | "hook_approval_requirement" => Ok(GeneratedField::HookApprovalRequirement),
                            "conversationId" | "conversation_id" => Ok(GeneratedField::ConversationId),
                            "adminCommandDenylist" | "admin_command_denylist" => Ok(GeneratedField::AdminCommandDenylist),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellArgs;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ShellArgs")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ShellArgs, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut command__ = None;
                let mut working_directory__ = None;
                let mut timeout__ = None;
                let mut tool_call_id__ = None;
                let mut simple_commands__ = None;
                let mut has_input_redirect__ = None;
                let mut has_output_redirect__ = None;
                let mut parsing_result__ = None;
                let mut requested_sandbox_policy__ = None;
                let mut file_output_threshold_bytes__ = None;
                let mut is_background__ = None;
                let mut skip_approval__ = None;
                let mut timeout_behavior__ = None;
                let mut hard_timeout__ = None;
                let mut description__ = None;
                let mut classifier_result__ = None;
                let mut close_stdin__ = None;
                let mut output_notification__ = None;
                let mut smart_mode_approval__ = None;
                let mut hook_approval_requirement__ = None;
                let mut conversation_id__ = None;
                let mut admin_command_denylist__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Command => {
                            if command__.is_some() {
                                return Err(serde::de::Error::duplicate_field("command"));
                            }
                            command__ = Some(map_.next_value()?);
                        }
                        GeneratedField::WorkingDirectory => {
                            if working_directory__.is_some() {
                                return Err(serde::de::Error::duplicate_field("workingDirectory"));
                            }
                            working_directory__ = Some(map_.next_value()?);
                        }
                        GeneratedField::Timeout => {
                            if timeout__.is_some() {
                                return Err(serde::de::Error::duplicate_field("timeout"));
                            }
                            timeout__ = 
                                Some(map_.next_value::<::pbjson::private::NumberDeserialize<_>>()?.0)
                            ;
                        }
                        GeneratedField::ToolCallId => {
                            if tool_call_id__.is_some() {
                                return Err(serde::de::Error::duplicate_field("toolCallId"));
                            }
                            tool_call_id__ = Some(map_.next_value()?);
                        }
                        GeneratedField::SimpleCommands => {
                            if simple_commands__.is_some() {
                                return Err(serde::de::Error::duplicate_field("simpleCommands"));
                            }
                            simple_commands__ = Some(map_.next_value()?);
                        }
                        GeneratedField::HasInputRedirect => {
                            if has_input_redirect__.is_some() {
                                return Err(serde::de::Error::duplicate_field("hasInputRedirect"));
                            }
                            has_input_redirect__ = Some(map_.next_value()?);
                        }
                        GeneratedField::HasOutputRedirect => {
                            if has_output_redirect__.is_some() {
                                return Err(serde::de::Error::duplicate_field("hasOutputRedirect"));
                            }
                            has_output_redirect__ = Some(map_.next_value()?);
                        }
                        GeneratedField::ParsingResult => {
                            if parsing_result__.is_some() {
                                return Err(serde::de::Error::duplicate_field("parsingResult"));
                            }
                            parsing_result__ = map_.next_value()?;
                        }
                        GeneratedField::RequestedSandboxPolicy => {
                            if requested_sandbox_policy__.is_some() {
                                return Err(serde::de::Error::duplicate_field("requestedSandboxPolicy"));
                            }
                            requested_sandbox_policy__ = map_.next_value()?;
                        }
                        GeneratedField::FileOutputThresholdBytes => {
                            if file_output_threshold_bytes__.is_some() {
                                return Err(serde::de::Error::duplicate_field("fileOutputThresholdBytes"));
                            }
                            file_output_threshold_bytes__ = 
                                map_.next_value::<::std::option::Option<::pbjson::private::NumberDeserialize<_>>>()?.map(|x| x.0)
                            ;
                        }
                        GeneratedField::IsBackground => {
                            if is_background__.is_some() {
                                return Err(serde::de::Error::duplicate_field("isBackground"));
                            }
                            is_background__ = Some(map_.next_value()?);
                        }
                        GeneratedField::SkipApproval => {
                            if skip_approval__.is_some() {
                                return Err(serde::de::Error::duplicate_field("skipApproval"));
                            }
                            skip_approval__ = Some(map_.next_value()?);
                        }
                        GeneratedField::TimeoutBehavior => {
                            if timeout_behavior__.is_some() {
                                return Err(serde::de::Error::duplicate_field("timeoutBehavior"));
                            }
                            timeout_behavior__ = Some(map_.next_value::<TimeoutBehavior>()? as i32);
                        }
                        GeneratedField::HardTimeout => {
                            if hard_timeout__.is_some() {
                                return Err(serde::de::Error::duplicate_field("hardTimeout"));
                            }
                            hard_timeout__ = 
                                map_.next_value::<::std::option::Option<::pbjson::private::NumberDeserialize<_>>>()?.map(|x| x.0)
                            ;
                        }
                        GeneratedField::Description => {
                            if description__.is_some() {
                                return Err(serde::de::Error::duplicate_field("description"));
                            }
                            description__ = map_.next_value()?;
                        }
                        GeneratedField::ClassifierResult => {
                            if classifier_result__.is_some() {
                                return Err(serde::de::Error::duplicate_field("classifierResult"));
                            }
                            classifier_result__ = map_.next_value()?;
                        }
                        GeneratedField::CloseStdin => {
                            if close_stdin__.is_some() {
                                return Err(serde::de::Error::duplicate_field("closeStdin"));
                            }
                            close_stdin__ = Some(map_.next_value()?);
                        }
                        GeneratedField::OutputNotification => {
                            if output_notification__.is_some() {
                                return Err(serde::de::Error::duplicate_field("outputNotification"));
                            }
                            output_notification__ = map_.next_value()?;
                        }
                        GeneratedField::SmartModeApproval => {
                            if smart_mode_approval__.is_some() {
                                return Err(serde::de::Error::duplicate_field("smartModeApproval"));
                            }
                            smart_mode_approval__ = map_.next_value()?;
                        }
                        GeneratedField::HookApprovalRequirement => {
                            if hook_approval_requirement__.is_some() {
                                return Err(serde::de::Error::duplicate_field("hookApprovalRequirement"));
                            }
                            hook_approval_requirement__ = map_.next_value()?;
                        }
                        GeneratedField::ConversationId => {
                            if conversation_id__.is_some() {
                                return Err(serde::de::Error::duplicate_field("conversationId"));
                            }
                            conversation_id__ = map_.next_value()?;
                        }
                        GeneratedField::AdminCommandDenylist => {
                            if admin_command_denylist__.is_some() {
                                return Err(serde::de::Error::duplicate_field("adminCommandDenylist"));
                            }
                            admin_command_denylist__ = Some(map_.next_value()?);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ShellArgs {
                    command: command__.unwrap_or_default(),
                    working_directory: working_directory__.unwrap_or_default(),
                    timeout: timeout__.unwrap_or_default(),
                    tool_call_id: tool_call_id__.unwrap_or_default(),
                    simple_commands: simple_commands__.unwrap_or_default(),
                    has_input_redirect: has_input_redirect__.unwrap_or_default(),
                    has_output_redirect: has_output_redirect__.unwrap_or_default(),
                    parsing_result: parsing_result__,
                    requested_sandbox_policy: requested_sandbox_policy__,
                    file_output_threshold_bytes: file_output_threshold_bytes__,
                    is_background: is_background__.unwrap_or_default(),
                    skip_approval: skip_approval__.unwrap_or_default(),
                    timeout_behavior: timeout_behavior__.unwrap_or_default(),
                    hard_timeout: hard_timeout__,
                    description: description__,
                    classifier_result: classifier_result__,
                    close_stdin: close_stdin__.unwrap_or_default(),
                    output_notification: output_notification__,
                    smart_mode_approval: smart_mode_approval__,
                    hook_approval_requirement: hook_approval_requirement__,
                    conversation_id: conversation_id__,
                    admin_command_denylist: admin_command_denylist__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ShellArgs", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ShellBackgroundReason {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let variant = match self {
            Self::Unspecified => "SHELL_BACKGROUND_REASON_UNSPECIFIED",
            Self::Timeout => "SHELL_BACKGROUND_REASON_TIMEOUT",
            Self::UserRequest => "SHELL_BACKGROUND_REASON_USER_REQUEST",
        };
        serializer.serialize_str(variant)
    }
}
impl<'de> serde::Deserialize<'de> for ShellBackgroundReason {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "SHELL_BACKGROUND_REASON_UNSPECIFIED",
            "SHELL_BACKGROUND_REASON_TIMEOUT",
            "SHELL_BACKGROUND_REASON_USER_REQUEST",
        ];

        struct GeneratedVisitor;

        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellBackgroundReason;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(formatter, "expected one of: {:?}", &FIELDS)
            }

            fn visit_i64<E>(self, v: i64) -> std::result::Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                i32::try_from(v)
                    .ok()
                    .and_then(|x| x.try_into().ok())
                    .ok_or_else(|| {
                        serde::de::Error::invalid_value(serde::de::Unexpected::Signed(v), &self)
                    })
            }

            fn visit_u64<E>(self, v: u64) -> std::result::Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                i32::try_from(v)
                    .ok()
                    .and_then(|x| x.try_into().ok())
                    .ok_or_else(|| {
                        serde::de::Error::invalid_value(serde::de::Unexpected::Unsigned(v), &self)
                    })
            }

            fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                match value {
                    "SHELL_BACKGROUND_REASON_UNSPECIFIED" => Ok(ShellBackgroundReason::Unspecified),
                    "SHELL_BACKGROUND_REASON_TIMEOUT" => Ok(ShellBackgroundReason::Timeout),
                    "SHELL_BACKGROUND_REASON_USER_REQUEST" => Ok(ShellBackgroundReason::UserRequest),
                    _ => Err(serde::de::Error::unknown_variant(value, FIELDS)),
                }
            }
        }
        deserializer.deserialize_any(GeneratedVisitor)
    }
}
impl serde::Serialize for ShellPermissionDenied {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.command.is_empty() {
            len += 1;
        }
        if !self.working_directory.is_empty() {
            len += 1;
        }
        if !self.error.is_empty() {
            len += 1;
        }
        if self.is_readonly {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ShellPermissionDenied", len)?;
        if !self.command.is_empty() {
            struct_ser.serialize_field("command", &self.command)?;
        }
        if !self.working_directory.is_empty() {
            struct_ser.serialize_field("workingDirectory", &self.working_directory)?;
        }
        if !self.error.is_empty() {
            struct_ser.serialize_field("error", &self.error)?;
        }
        if self.is_readonly {
            struct_ser.serialize_field("isReadonly", &self.is_readonly)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ShellPermissionDenied {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "command",
            "working_directory",
            "workingDirectory",
            "error",
            "is_readonly",
            "isReadonly",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Command,
            WorkingDirectory,
            Error,
            IsReadonly,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "command" => Ok(GeneratedField::Command),
                            "workingDirectory" | "working_directory" => Ok(GeneratedField::WorkingDirectory),
                            "error" => Ok(GeneratedField::Error),
                            "isReadonly" | "is_readonly" => Ok(GeneratedField::IsReadonly),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellPermissionDenied;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ShellPermissionDenied")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ShellPermissionDenied, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut command__ = None;
                let mut working_directory__ = None;
                let mut error__ = None;
                let mut is_readonly__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Command => {
                            if command__.is_some() {
                                return Err(serde::de::Error::duplicate_field("command"));
                            }
                            command__ = Some(map_.next_value()?);
                        }
                        GeneratedField::WorkingDirectory => {
                            if working_directory__.is_some() {
                                return Err(serde::de::Error::duplicate_field("workingDirectory"));
                            }
                            working_directory__ = Some(map_.next_value()?);
                        }
                        GeneratedField::Error => {
                            if error__.is_some() {
                                return Err(serde::de::Error::duplicate_field("error"));
                            }
                            error__ = Some(map_.next_value()?);
                        }
                        GeneratedField::IsReadonly => {
                            if is_readonly__.is_some() {
                                return Err(serde::de::Error::duplicate_field("isReadonly"));
                            }
                            is_readonly__ = Some(map_.next_value()?);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ShellPermissionDenied {
                    command: command__.unwrap_or_default(),
                    working_directory: working_directory__.unwrap_or_default(),
                    error: error__.unwrap_or_default(),
                    is_readonly: is_readonly__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ShellPermissionDenied", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ShellRejected {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.command.is_empty() {
            len += 1;
        }
        if !self.working_directory.is_empty() {
            len += 1;
        }
        if !self.reason.is_empty() {
            len += 1;
        }
        if self.is_readonly {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ShellRejected", len)?;
        if !self.command.is_empty() {
            struct_ser.serialize_field("command", &self.command)?;
        }
        if !self.working_directory.is_empty() {
            struct_ser.serialize_field("workingDirectory", &self.working_directory)?;
        }
        if !self.reason.is_empty() {
            struct_ser.serialize_field("reason", &self.reason)?;
        }
        if self.is_readonly {
            struct_ser.serialize_field("isReadonly", &self.is_readonly)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ShellRejected {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "command",
            "working_directory",
            "workingDirectory",
            "reason",
            "is_readonly",
            "isReadonly",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Command,
            WorkingDirectory,
            Reason,
            IsReadonly,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "command" => Ok(GeneratedField::Command),
                            "workingDirectory" | "working_directory" => Ok(GeneratedField::WorkingDirectory),
                            "reason" => Ok(GeneratedField::Reason),
                            "isReadonly" | "is_readonly" => Ok(GeneratedField::IsReadonly),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellRejected;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ShellRejected")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ShellRejected, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut command__ = None;
                let mut working_directory__ = None;
                let mut reason__ = None;
                let mut is_readonly__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Command => {
                            if command__.is_some() {
                                return Err(serde::de::Error::duplicate_field("command"));
                            }
                            command__ = Some(map_.next_value()?);
                        }
                        GeneratedField::WorkingDirectory => {
                            if working_directory__.is_some() {
                                return Err(serde::de::Error::duplicate_field("workingDirectory"));
                            }
                            working_directory__ = Some(map_.next_value()?);
                        }
                        GeneratedField::Reason => {
                            if reason__.is_some() {
                                return Err(serde::de::Error::duplicate_field("reason"));
                            }
                            reason__ = Some(map_.next_value()?);
                        }
                        GeneratedField::IsReadonly => {
                            if is_readonly__.is_some() {
                                return Err(serde::de::Error::duplicate_field("isReadonly"));
                            }
                            is_readonly__ = Some(map_.next_value()?);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ShellRejected {
                    command: command__.unwrap_or_default(),
                    working_directory: working_directory__.unwrap_or_default(),
                    reason: reason__.unwrap_or_default(),
                    is_readonly: is_readonly__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ShellRejected", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ShellSandboxUnsupported {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.command.is_empty() {
            len += 1;
        }
        if !self.working_directory.is_empty() {
            len += 1;
        }
        if !self.sandbox_policy_type.is_empty() {
            len += 1;
        }
        if !self.reason.is_empty() {
            len += 1;
        }
        if self.is_readonly {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ShellSandboxUnsupported", len)?;
        if !self.command.is_empty() {
            struct_ser.serialize_field("command", &self.command)?;
        }
        if !self.working_directory.is_empty() {
            struct_ser.serialize_field("workingDirectory", &self.working_directory)?;
        }
        if !self.sandbox_policy_type.is_empty() {
            struct_ser.serialize_field("sandboxPolicyType", &self.sandbox_policy_type)?;
        }
        if !self.reason.is_empty() {
            struct_ser.serialize_field("reason", &self.reason)?;
        }
        if self.is_readonly {
            struct_ser.serialize_field("isReadonly", &self.is_readonly)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ShellSandboxUnsupported {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "command",
            "working_directory",
            "workingDirectory",
            "sandbox_policy_type",
            "sandboxPolicyType",
            "reason",
            "is_readonly",
            "isReadonly",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Command,
            WorkingDirectory,
            SandboxPolicyType,
            Reason,
            IsReadonly,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "command" => Ok(GeneratedField::Command),
                            "workingDirectory" | "working_directory" => Ok(GeneratedField::WorkingDirectory),
                            "sandboxPolicyType" | "sandbox_policy_type" => Ok(GeneratedField::SandboxPolicyType),
                            "reason" => Ok(GeneratedField::Reason),
                            "isReadonly" | "is_readonly" => Ok(GeneratedField::IsReadonly),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellSandboxUnsupported;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ShellSandboxUnsupported")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ShellSandboxUnsupported, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut command__ = None;
                let mut working_directory__ = None;
                let mut sandbox_policy_type__ = None;
                let mut reason__ = None;
                let mut is_readonly__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Command => {
                            if command__.is_some() {
                                return Err(serde::de::Error::duplicate_field("command"));
                            }
                            command__ = Some(map_.next_value()?);
                        }
                        GeneratedField::WorkingDirectory => {
                            if working_directory__.is_some() {
                                return Err(serde::de::Error::duplicate_field("workingDirectory"));
                            }
                            working_directory__ = Some(map_.next_value()?);
                        }
                        GeneratedField::SandboxPolicyType => {
                            if sandbox_policy_type__.is_some() {
                                return Err(serde::de::Error::duplicate_field("sandboxPolicyType"));
                            }
                            sandbox_policy_type__ = Some(map_.next_value()?);
                        }
                        GeneratedField::Reason => {
                            if reason__.is_some() {
                                return Err(serde::de::Error::duplicate_field("reason"));
                            }
                            reason__ = Some(map_.next_value()?);
                        }
                        GeneratedField::IsReadonly => {
                            if is_readonly__.is_some() {
                                return Err(serde::de::Error::duplicate_field("isReadonly"));
                            }
                            is_readonly__ = Some(map_.next_value()?);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ShellSandboxUnsupported {
                    command: command__.unwrap_or_default(),
                    working_directory: working_directory__.unwrap_or_default(),
                    sandbox_policy_type: sandbox_policy_type__.unwrap_or_default(),
                    reason: reason__.unwrap_or_default(),
                    is_readonly: is_readonly__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ShellSandboxUnsupported", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ShellStream {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if self.event.is_some() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ShellStream", len)?;
        if let Some(v) = self.event.as_ref() {
            match v {
                shell_stream::Event::Stdout(v) => {
                    struct_ser.serialize_field("stdout", v)?;
                }
                shell_stream::Event::Stderr(v) => {
                    struct_ser.serialize_field("stderr", v)?;
                }
                shell_stream::Event::Exit(v) => {
                    struct_ser.serialize_field("exit", v)?;
                }
                shell_stream::Event::Start(v) => {
                    struct_ser.serialize_field("start", v)?;
                }
                shell_stream::Event::Rejected(v) => {
                    struct_ser.serialize_field("rejected", v)?;
                }
                shell_stream::Event::PermissionDenied(v) => {
                    struct_ser.serialize_field("permissionDenied", v)?;
                }
                shell_stream::Event::Backgrounded(v) => {
                    struct_ser.serialize_field("backgrounded", v)?;
                }
                shell_stream::Event::HookContext(v) => {
                    struct_ser.serialize_field("hookContext", v)?;
                }
                shell_stream::Event::SandboxUnsupported(v) => {
                    struct_ser.serialize_field("sandboxUnsupported", v)?;
                }
            }
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ShellStream {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "stdout",
            "stderr",
            "exit",
            "start",
            "rejected",
            "permission_denied",
            "permissionDenied",
            "backgrounded",
            "hook_context",
            "hookContext",
            "sandbox_unsupported",
            "sandboxUnsupported",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Stdout,
            Stderr,
            Exit,
            Start,
            Rejected,
            PermissionDenied,
            Backgrounded,
            HookContext,
            SandboxUnsupported,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "stdout" => Ok(GeneratedField::Stdout),
                            "stderr" => Ok(GeneratedField::Stderr),
                            "exit" => Ok(GeneratedField::Exit),
                            "start" => Ok(GeneratedField::Start),
                            "rejected" => Ok(GeneratedField::Rejected),
                            "permissionDenied" | "permission_denied" => Ok(GeneratedField::PermissionDenied),
                            "backgrounded" => Ok(GeneratedField::Backgrounded),
                            "hookContext" | "hook_context" => Ok(GeneratedField::HookContext),
                            "sandboxUnsupported" | "sandbox_unsupported" => Ok(GeneratedField::SandboxUnsupported),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellStream;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ShellStream")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ShellStream, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut event__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Stdout => {
                            if event__.is_some() {
                                return Err(serde::de::Error::duplicate_field("stdout"));
                            }
                            event__ = map_.next_value::<::std::option::Option<_>>()?.map(shell_stream::Event::Stdout)
;
                        }
                        GeneratedField::Stderr => {
                            if event__.is_some() {
                                return Err(serde::de::Error::duplicate_field("stderr"));
                            }
                            event__ = map_.next_value::<::std::option::Option<_>>()?.map(shell_stream::Event::Stderr)
;
                        }
                        GeneratedField::Exit => {
                            if event__.is_some() {
                                return Err(serde::de::Error::duplicate_field("exit"));
                            }
                            event__ = map_.next_value::<::std::option::Option<_>>()?.map(shell_stream::Event::Exit)
;
                        }
                        GeneratedField::Start => {
                            if event__.is_some() {
                                return Err(serde::de::Error::duplicate_field("start"));
                            }
                            event__ = map_.next_value::<::std::option::Option<_>>()?.map(shell_stream::Event::Start)
;
                        }
                        GeneratedField::Rejected => {
                            if event__.is_some() {
                                return Err(serde::de::Error::duplicate_field("rejected"));
                            }
                            event__ = map_.next_value::<::std::option::Option<_>>()?.map(shell_stream::Event::Rejected)
;
                        }
                        GeneratedField::PermissionDenied => {
                            if event__.is_some() {
                                return Err(serde::de::Error::duplicate_field("permissionDenied"));
                            }
                            event__ = map_.next_value::<::std::option::Option<_>>()?.map(shell_stream::Event::PermissionDenied)
;
                        }
                        GeneratedField::Backgrounded => {
                            if event__.is_some() {
                                return Err(serde::de::Error::duplicate_field("backgrounded"));
                            }
                            event__ = map_.next_value::<::std::option::Option<_>>()?.map(shell_stream::Event::Backgrounded)
;
                        }
                        GeneratedField::HookContext => {
                            if event__.is_some() {
                                return Err(serde::de::Error::duplicate_field("hookContext"));
                            }
                            event__ = map_.next_value::<::std::option::Option<_>>()?.map(shell_stream::Event::HookContext)
;
                        }
                        GeneratedField::SandboxUnsupported => {
                            if event__.is_some() {
                                return Err(serde::de::Error::duplicate_field("sandboxUnsupported"));
                            }
                            event__ = map_.next_value::<::std::option::Option<_>>()?.map(shell_stream::Event::SandboxUnsupported)
;
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ShellStream {
                    event: event__,
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ShellStream", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ShellStreamBackgrounded {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if self.shell_id != 0 {
            len += 1;
        }
        if !self.command.is_empty() {
            len += 1;
        }
        if !self.working_directory.is_empty() {
            len += 1;
        }
        if self.pid.is_some() {
            len += 1;
        }
        if self.ms_to_wait.is_some() {
            len += 1;
        }
        if self.reason.is_some() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ShellStreamBackgrounded", len)?;
        if self.shell_id != 0 {
            struct_ser.serialize_field("shellId", &self.shell_id)?;
        }
        if !self.command.is_empty() {
            struct_ser.serialize_field("command", &self.command)?;
        }
        if !self.working_directory.is_empty() {
            struct_ser.serialize_field("workingDirectory", &self.working_directory)?;
        }
        if let Some(v) = self.pid.as_ref() {
            struct_ser.serialize_field("pid", v)?;
        }
        if let Some(v) = self.ms_to_wait.as_ref() {
            struct_ser.serialize_field("msToWait", v)?;
        }
        if let Some(v) = self.reason.as_ref() {
            let v = ShellBackgroundReason::try_from(*v)
                .map_err(|_| serde::ser::Error::custom(format!("Invalid variant {}", *v)))?;
            struct_ser.serialize_field("reason", &v)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ShellStreamBackgrounded {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "shell_id",
            "shellId",
            "command",
            "working_directory",
            "workingDirectory",
            "pid",
            "ms_to_wait",
            "msToWait",
            "reason",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            ShellId,
            Command,
            WorkingDirectory,
            Pid,
            MsToWait,
            Reason,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "shellId" | "shell_id" => Ok(GeneratedField::ShellId),
                            "command" => Ok(GeneratedField::Command),
                            "workingDirectory" | "working_directory" => Ok(GeneratedField::WorkingDirectory),
                            "pid" => Ok(GeneratedField::Pid),
                            "msToWait" | "ms_to_wait" => Ok(GeneratedField::MsToWait),
                            "reason" => Ok(GeneratedField::Reason),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellStreamBackgrounded;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ShellStreamBackgrounded")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ShellStreamBackgrounded, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut shell_id__ = None;
                let mut command__ = None;
                let mut working_directory__ = None;
                let mut pid__ = None;
                let mut ms_to_wait__ = None;
                let mut reason__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::ShellId => {
                            if shell_id__.is_some() {
                                return Err(serde::de::Error::duplicate_field("shellId"));
                            }
                            shell_id__ = 
                                Some(map_.next_value::<::pbjson::private::NumberDeserialize<_>>()?.0)
                            ;
                        }
                        GeneratedField::Command => {
                            if command__.is_some() {
                                return Err(serde::de::Error::duplicate_field("command"));
                            }
                            command__ = Some(map_.next_value()?);
                        }
                        GeneratedField::WorkingDirectory => {
                            if working_directory__.is_some() {
                                return Err(serde::de::Error::duplicate_field("workingDirectory"));
                            }
                            working_directory__ = Some(map_.next_value()?);
                        }
                        GeneratedField::Pid => {
                            if pid__.is_some() {
                                return Err(serde::de::Error::duplicate_field("pid"));
                            }
                            pid__ = 
                                map_.next_value::<::std::option::Option<::pbjson::private::NumberDeserialize<_>>>()?.map(|x| x.0)
                            ;
                        }
                        GeneratedField::MsToWait => {
                            if ms_to_wait__.is_some() {
                                return Err(serde::de::Error::duplicate_field("msToWait"));
                            }
                            ms_to_wait__ = 
                                map_.next_value::<::std::option::Option<::pbjson::private::NumberDeserialize<_>>>()?.map(|x| x.0)
                            ;
                        }
                        GeneratedField::Reason => {
                            if reason__.is_some() {
                                return Err(serde::de::Error::duplicate_field("reason"));
                            }
                            reason__ = map_.next_value::<::std::option::Option<ShellBackgroundReason>>()?.map(|x| x as i32);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ShellStreamBackgrounded {
                    shell_id: shell_id__.unwrap_or_default(),
                    command: command__.unwrap_or_default(),
                    working_directory: working_directory__.unwrap_or_default(),
                    pid: pid__,
                    ms_to_wait: ms_to_wait__,
                    reason: reason__,
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ShellStreamBackgrounded", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ShellStreamExit {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if self.code != 0 {
            len += 1;
        }
        if !self.cwd.is_empty() {
            len += 1;
        }
        if self.output_location.is_some() {
            len += 1;
        }
        if self.aborted {
            len += 1;
        }
        if self.abort_reason.is_some() {
            len += 1;
        }
        if self.local_execution_time_ms.is_some() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ShellStreamExit", len)?;
        if self.code != 0 {
            struct_ser.serialize_field("code", &self.code)?;
        }
        if !self.cwd.is_empty() {
            struct_ser.serialize_field("cwd", &self.cwd)?;
        }
        if let Some(v) = self.output_location.as_ref() {
            struct_ser.serialize_field("outputLocation", v)?;
        }
        if self.aborted {
            struct_ser.serialize_field("aborted", &self.aborted)?;
        }
        if let Some(v) = self.abort_reason.as_ref() {
            let v = ShellAbortReason::try_from(*v)
                .map_err(|_| serde::ser::Error::custom(format!("Invalid variant {}", *v)))?;
            struct_ser.serialize_field("abortReason", &v)?;
        }
        if let Some(v) = self.local_execution_time_ms.as_ref() {
            struct_ser.serialize_field("localExecutionTimeMs", v)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ShellStreamExit {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "code",
            "cwd",
            "output_location",
            "outputLocation",
            "aborted",
            "abort_reason",
            "abortReason",
            "local_execution_time_ms",
            "localExecutionTimeMs",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Code,
            Cwd,
            OutputLocation,
            Aborted,
            AbortReason,
            LocalExecutionTimeMs,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "code" => Ok(GeneratedField::Code),
                            "cwd" => Ok(GeneratedField::Cwd),
                            "outputLocation" | "output_location" => Ok(GeneratedField::OutputLocation),
                            "aborted" => Ok(GeneratedField::Aborted),
                            "abortReason" | "abort_reason" => Ok(GeneratedField::AbortReason),
                            "localExecutionTimeMs" | "local_execution_time_ms" => Ok(GeneratedField::LocalExecutionTimeMs),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellStreamExit;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ShellStreamExit")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ShellStreamExit, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut code__ = None;
                let mut cwd__ = None;
                let mut output_location__ = None;
                let mut aborted__ = None;
                let mut abort_reason__ = None;
                let mut local_execution_time_ms__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Code => {
                            if code__.is_some() {
                                return Err(serde::de::Error::duplicate_field("code"));
                            }
                            code__ = 
                                Some(map_.next_value::<::pbjson::private::NumberDeserialize<_>>()?.0)
                            ;
                        }
                        GeneratedField::Cwd => {
                            if cwd__.is_some() {
                                return Err(serde::de::Error::duplicate_field("cwd"));
                            }
                            cwd__ = Some(map_.next_value()?);
                        }
                        GeneratedField::OutputLocation => {
                            if output_location__.is_some() {
                                return Err(serde::de::Error::duplicate_field("outputLocation"));
                            }
                            output_location__ = map_.next_value()?;
                        }
                        GeneratedField::Aborted => {
                            if aborted__.is_some() {
                                return Err(serde::de::Error::duplicate_field("aborted"));
                            }
                            aborted__ = Some(map_.next_value()?);
                        }
                        GeneratedField::AbortReason => {
                            if abort_reason__.is_some() {
                                return Err(serde::de::Error::duplicate_field("abortReason"));
                            }
                            abort_reason__ = map_.next_value::<::std::option::Option<ShellAbortReason>>()?.map(|x| x as i32);
                        }
                        GeneratedField::LocalExecutionTimeMs => {
                            if local_execution_time_ms__.is_some() {
                                return Err(serde::de::Error::duplicate_field("localExecutionTimeMs"));
                            }
                            local_execution_time_ms__ = 
                                map_.next_value::<::std::option::Option<::pbjson::private::NumberDeserialize<_>>>()?.map(|x| x.0)
                            ;
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ShellStreamExit {
                    code: code__.unwrap_or_default(),
                    cwd: cwd__.unwrap_or_default(),
                    output_location: output_location__,
                    aborted: aborted__.unwrap_or_default(),
                    abort_reason: abort_reason__,
                    local_execution_time_ms: local_execution_time_ms__,
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ShellStreamExit", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ShellStreamHookContext {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.hook_additional_contexts.is_empty() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ShellStreamHookContext", len)?;
        if !self.hook_additional_contexts.is_empty() {
            struct_ser.serialize_field("hookAdditionalContexts", &self.hook_additional_contexts)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ShellStreamHookContext {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "hook_additional_contexts",
            "hookAdditionalContexts",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            HookAdditionalContexts,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "hookAdditionalContexts" | "hook_additional_contexts" => Ok(GeneratedField::HookAdditionalContexts),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellStreamHookContext;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ShellStreamHookContext")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ShellStreamHookContext, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut hook_additional_contexts__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::HookAdditionalContexts => {
                            if hook_additional_contexts__.is_some() {
                                return Err(serde::de::Error::duplicate_field("hookAdditionalContexts"));
                            }
                            hook_additional_contexts__ = Some(map_.next_value()?);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ShellStreamHookContext {
                    hook_additional_contexts: hook_additional_contexts__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ShellStreamHookContext", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ShellStreamStart {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if self.sandbox_policy.is_some() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ShellStreamStart", len)?;
        if let Some(v) = self.sandbox_policy.as_ref() {
            struct_ser.serialize_field("sandboxPolicy", v)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ShellStreamStart {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "sandbox_policy",
            "sandboxPolicy",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            SandboxPolicy,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "sandboxPolicy" | "sandbox_policy" => Ok(GeneratedField::SandboxPolicy),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellStreamStart;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ShellStreamStart")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ShellStreamStart, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut sandbox_policy__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::SandboxPolicy => {
                            if sandbox_policy__.is_some() {
                                return Err(serde::de::Error::duplicate_field("sandboxPolicy"));
                            }
                            sandbox_policy__ = map_.next_value()?;
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ShellStreamStart {
                    sandbox_policy: sandbox_policy__,
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ShellStreamStart", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ShellStreamStderr {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.data.is_empty() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ShellStreamStderr", len)?;
        if !self.data.is_empty() {
            struct_ser.serialize_field("data", &self.data)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ShellStreamStderr {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "data",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Data,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "data" => Ok(GeneratedField::Data),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellStreamStderr;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ShellStreamStderr")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ShellStreamStderr, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut data__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Data => {
                            if data__.is_some() {
                                return Err(serde::de::Error::duplicate_field("data"));
                            }
                            data__ = Some(map_.next_value()?);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ShellStreamStderr {
                    data: data__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ShellStreamStderr", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for ShellStreamStdout {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut len = 0;
        if !self.data.is_empty() {
            len += 1;
        }
        let mut struct_ser = serializer.serialize_struct("agent.v1.ShellStreamStdout", len)?;
        if !self.data.is_empty() {
            struct_ser.serialize_field("data", &self.data)?;
        }
        struct_ser.end()
    }
}
impl<'de> serde::Deserialize<'de> for ShellStreamStdout {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "data",
        ];

        #[allow(clippy::enum_variant_names)]
        enum GeneratedField {
            Data,
            __SkipField__,
        }
        impl<'de> serde::Deserialize<'de> for GeneratedField {
            fn deserialize<D>(deserializer: D) -> std::result::Result<GeneratedField, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct GeneratedVisitor;

                impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
                    type Value = GeneratedField;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(formatter, "expected one of: {:?}", &FIELDS)
                    }

                    #[allow(unused_variables)]
                    fn visit_str<E>(self, value: &str) -> std::result::Result<GeneratedField, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "data" => Ok(GeneratedField::Data),
                            _ => Ok(GeneratedField::__SkipField__),
                        }
                    }
                }
                deserializer.deserialize_identifier(GeneratedVisitor)
            }
        }
        struct GeneratedVisitor;
        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = ShellStreamStdout;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("struct agent.v1.ShellStreamStdout")
            }

            fn visit_map<V>(self, mut map_: V) -> std::result::Result<ShellStreamStdout, V::Error>
                where
                    V: serde::de::MapAccess<'de>,
            {
                let mut data__ = None;
                while let Some(k) = map_.next_key()? {
                    match k {
                        GeneratedField::Data => {
                            if data__.is_some() {
                                return Err(serde::de::Error::duplicate_field("data"));
                            }
                            data__ = Some(map_.next_value()?);
                        }
                        GeneratedField::__SkipField__ => {
                            let _ = map_.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ShellStreamStdout {
                    data: data__.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_struct("agent.v1.ShellStreamStdout", FIELDS, GeneratedVisitor)
    }
}
impl serde::Serialize for TimeoutBehavior {
    #[allow(deprecated)]
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let variant = match self {
            Self::Unspecified => "TIMEOUT_BEHAVIOR_UNSPECIFIED",
            Self::Cancel => "TIMEOUT_BEHAVIOR_CANCEL",
            Self::Background => "TIMEOUT_BEHAVIOR_BACKGROUND",
        };
        serializer.serialize_str(variant)
    }
}
impl<'de> serde::Deserialize<'de> for TimeoutBehavior {
    #[allow(deprecated)]
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "TIMEOUT_BEHAVIOR_UNSPECIFIED",
            "TIMEOUT_BEHAVIOR_CANCEL",
            "TIMEOUT_BEHAVIOR_BACKGROUND",
        ];

        struct GeneratedVisitor;

        impl<'de> serde::de::Visitor<'de> for GeneratedVisitor {
            type Value = TimeoutBehavior;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(formatter, "expected one of: {:?}", &FIELDS)
            }

            fn visit_i64<E>(self, v: i64) -> std::result::Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                i32::try_from(v)
                    .ok()
                    .and_then(|x| x.try_into().ok())
                    .ok_or_else(|| {
                        serde::de::Error::invalid_value(serde::de::Unexpected::Signed(v), &self)
                    })
            }

            fn visit_u64<E>(self, v: u64) -> std::result::Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                i32::try_from(v)
                    .ok()
                    .and_then(|x| x.try_into().ok())
                    .ok_or_else(|| {
                        serde::de::Error::invalid_value(serde::de::Unexpected::Unsigned(v), &self)
                    })
            }

            fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                match value {
                    "TIMEOUT_BEHAVIOR_UNSPECIFIED" => Ok(TimeoutBehavior::Unspecified),
                    "TIMEOUT_BEHAVIOR_CANCEL" => Ok(TimeoutBehavior::Cancel),
                    "TIMEOUT_BEHAVIOR_BACKGROUND" => Ok(TimeoutBehavior::Background),
                    _ => Err(serde::de::Error::unknown_variant(value, FIELDS)),
                }
            }
        }
        deserializer.deserialize_any(GeneratedVisitor)
    }
}
