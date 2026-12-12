use std::{collections::HashMap, sync::Arc};

use futures::stream::BoxStream;
use reqwest::{
    Client,
    header::{HeaderName, HeaderValue},
};
use rmcp::{
    RoleClient, ServiceExt,
    model::{
        CallToolRequestParams, ClientConfig, ClientJsonRpcMessage, Implementation, JsonObject,
        ProtocolVersion, Tool,
    },
    service::RunningService,
    transport::{
        StreamableHttpClientTransport,
        streamable_http_client::{
            SseError, StreamableHttpClient, StreamableHttpClientTransportConfig,
            StreamableHttpError, StreamableHttpPostResponse, StreamableHttpResponseLimits,
        },
    },
};
use serde_json::Value;
use sse_stream::Sse;
use url::Url;

use crate::net::{PublicHttp, check_destination};

use super::{Credential, RemoteError, Result};

const MAX_RESPONSE: usize = 256 * 1024;
type Headers = HashMap<HeaderName, HeaderValue>;
type Stream = BoxStream<'static, std::result::Result<Sse, SseError>>;
type HttpError = StreamableHttpError<reqwest::Error>;
type Response<T> = std::result::Result<T, HttpError>;
pub(super) type Guard = Arc<dyn Fn() -> bool + Send + Sync>;

pub(super) struct Peer(RunningService<RoleClient, ClientConfig>);

impl Peer {
    pub async fn connect(
        http: &PublicHttp,
        endpoint: &Url,
        credential: Option<&Credential>,
        guard: Guard,
    ) -> Result<Self> {
        let version = ProtocolVersion::V_2025_11_25;
        let mut config = StreamableHttpClientTransportConfig::with_uri(endpoint.as_str())
            .max_json_response_size(MAX_RESPONSE)
            .max_sse_event_size(MAX_RESPONSE)
            .max_error_response_size(0)
            .max_concurrent_requests(1)
            .reinit_on_expired_session(false);
        if let Some(credential) = credential {
            config = config.auth_header(credential.token()?);
        }
        let transport = StreamableHttpClientTransport::with_client(
            ClientGate {
                http: http.client(),
                endpoint: endpoint.clone(),
                guard,
            },
            config,
        );
        let client = ClientConfig::new(
            Default::default(),
            Implementation::new("Runtap", env!("CARGO_PKG_VERSION")),
        )
        .with_protocol_version(version.clone())
        .serve(transport)
        .await
        .map_err(|error| {
            error
                .auth_challenge()
                .filter(|_| credential.is_none())
                .map_or_else(
                    || {
                        if error.is_authorization_required() {
                            RemoteError::Connect
                        } else {
                            RemoteError::Unavailable
                        }
                    },
                    |challenge| RemoteError::Challenge(challenge.to_owned()),
                )
        })?;
        if client
            .peer_info()
            .is_none_or(|info| info.protocol_version != version)
        {
            return Err(RemoteError::Unavailable);
        }
        Ok(Self(client))
    }

    pub async fn tools(&self) -> Result<Vec<Tool>> {
        let mut tools = self
            .0
            .list_all_tools_with_max_pages(4)
            .await
            .map_err(|error| {
                error.auth_challenge().map_or_else(
                    || RemoteError::Unavailable,
                    |challenge| RemoteError::Challenge(challenge.to_owned()),
                )
            })?
            .items;
        if tools.len() > 256 {
            return Err(RemoteError::InvalidTools);
        }
        tools.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        if tools.windows(2).any(|pair| pair[0].name == pair[1].name) {
            return Err(RemoteError::InvalidTools);
        }
        for tool in &mut tools {
            if tool.name.is_empty()
                || tool.name.len() > 80
                || !tool
                    .name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            {
                return Err(RemoteError::InvalidTools);
            }
            validate_schema(tool.input_schema.as_ref())?;
            if let Some(schema) = tool.output_schema.as_deref() {
                validate_schema(schema)?;
            }
            tool.icons = None;
            tool.meta = None;
        }
        Ok(tools)
    }

    pub async fn call(&self, tool: &str, input: JsonObject) -> Result<Value> {
        let result = self
            .0
            .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(input))
            .await
            .map_err(|error| {
                if error.auth_challenge().is_some() {
                    RemoteError::Connect
                } else {
                    RemoteError::OutcomeUnknown
                }
            })?;
        if result.is_error == Some(true) {
            return Err(RemoteError::ToolFailed);
        }
        match result.structured_content {
            Some(value) => Ok(value),
            None => serde_json::to_value(result.content).map_err(|_| RemoteError::Unavailable),
        }
    }
}

fn validate_schema(schema: &JsonObject) -> Result<()> {
    let schema = Value::Object(schema.clone());
    if serde_json::to_vec(&schema).map_or(true, |encoded| encoded.len() > 32 * 1024) {
        return Err(RemoteError::InvalidTools);
    }
    jsonschema::options()
        .offline()
        .build(&schema)
        .map_err(|_| RemoteError::InvalidTools)?;
    Ok(())
}

#[derive(Clone)]
struct ClientGate {
    http: Client,
    endpoint: Url,
    guard: Guard,
}

impl ClientGate {
    fn check(&self, uri: &str) -> Response<()> {
        if uri == self.endpoint.as_str()
            && check_destination(&self.endpoint, &self.endpoint).is_ok()
            && (self.guard)()
        {
            return Ok(());
        }
        Err(HttpError::Io(std::io::ErrorKind::PermissionDenied.into()))
    }
}

impl StreamableHttpClient for ClientGate {
    type Error = reqwest::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session: Option<Arc<str>>,
        auth: Option<String>,
        headers: Headers,
    ) -> Response<StreamableHttpPostResponse> {
        self.post_message_with_response_limits(
            uri,
            message,
            session,
            auth,
            headers,
            Default::default(),
        )
        .await
    }

    async fn post_message_with_response_limits(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session: Option<Arc<str>>,
        auth: Option<String>,
        headers: Headers,
        limits: StreamableHttpResponseLimits,
    ) -> Response<StreamableHttpPostResponse> {
        self.check(&uri)?;
        self.http
            .post_message_with_response_limits(uri, message, session, auth, headers, limits)
            .await
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session: Arc<str>,
        auth: Option<String>,
        headers: Headers,
    ) -> Response<()> {
        self.check(&uri)?;
        self.http.delete_session(uri, session, auth, headers).await
    }

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session: Option<Arc<str>>,
        last_event: Option<String>,
        auth: Option<String>,
        headers: Headers,
    ) -> Response<Stream> {
        self.get_stream_with_max_sse_event_size(
            uri,
            session,
            last_event,
            auth,
            headers,
            MAX_RESPONSE,
        )
        .await
    }

    async fn get_stream_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        session: Option<Arc<str>>,
        last_event: Option<String>,
        auth: Option<String>,
        headers: Headers,
        max: usize,
    ) -> Response<Stream> {
        self.check(&uri)?;
        self.http
            .get_stream_with_max_sse_event_size(uri, session, last_event, auth, headers, max)
            .await
    }
}
