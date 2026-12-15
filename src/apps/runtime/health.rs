use std::sync::atomic::AtomicU16;

use crate::{
    access::{AccountHealth, HealthBinding, HealthCheck, HealthState},
    runner::AccountSlot,
};

use super::*;

struct HealthCapabilities {
    runtime: AppRuntime,
    app: String,
    caller: Principal,
    version: String,
    slot: String,
    declaration: AccountSlot,
    account: String,
    binding: HealthBinding,
    provider_status: AtomicU16,
}

impl AppRuntime {
    fn health_manifest(&self, app: &str, slot: &str, actor: &Principal) -> Result<(String, Value)> {
        if !self.accounts.can_use(app, actor)? {
            return Err(InvocationError::Forbidden);
        }
        let (version, manifest) = self.active_manifest(app)?;
        if manifest["accounts"][slot]["health"] != Value::Bool(true) {
            return Err(InvocationError::Forbidden);
        }
        Ok((version, manifest))
    }

    pub(crate) fn account_health(
        &self,
        app: &str,
        slot: &str,
        account: &str,
        actor: &Principal,
    ) -> Result<Option<AccountHealth>> {
        let (version, manifest) = self.health_manifest(app, slot, actor)?;
        let declaration: AccountSlot =
            serde_json::from_value(manifest["accounts"][slot].clone())
                .map_err(|_| RunnerError::Invalid("account health manifest"))?;
        let check = HealthCheck {
            app,
            actor,
            account,
            slot: Slot::for_account(slot, &declaration),
            version: &version,
        };
        Ok(self.accounts.account_health(&check)?)
    }

    pub(crate) async fn check_account(
        &self,
        app: &str,
        slot: &str,
        account: &str,
        actor: &Principal,
    ) -> Result<AccountHealth> {
        let (version, _) = self.health_manifest(app, slot, actor)?;
        let build = self.workerd_build(app, &version)?;
        let declaration = build
            .manifest()
            .accounts
            .get(slot)
            .ok_or(InvocationError::Forbidden)?
            .clone();
        let check = HealthCheck {
            app,
            actor,
            account,
            slot: Slot::for_account(slot, &declaration),
            version: &version,
        };
        let binding = self.accounts.health_binding(&check)?;
        let capabilities = Arc::new(HealthCapabilities {
            runtime: self.clone(),
            app: app.into(),
            caller: actor.clone(),
            version: version.clone(),
            slot: slot.into(),
            declaration: declaration.clone(),
            account: account.into(),
            binding,
            provider_status: AtomicU16::new(0),
        });
        let result = match self.runner.admit().await {
            Ok(sandbox) => {
                sandbox
                    .execute(
                        &build,
                        Invocation::AccountHealth(slot, declaration.many.then_some(account)),
                        Some((
                            Caller::User {
                                id: actor.subject().into(),
                            },
                            capabilities.clone(),
                        )),
                        None,
                    )
                    .await
            }
            Err(error) => Err(error),
        };
        let status = capabilities.provider_status.load(Ordering::Acquire);
        let state = match status {
            200..=299 if result.is_ok() => HealthState::Healthy,
            401 => HealthState::Rejected,
            403 => HealthState::MissingPermissions,
            429 | 500..=599 => HealthState::Unavailable,
            _ if matches!(result, Err(RunnerError::Busy | RunnerError::Deadline)) => {
                HealthState::Unavailable
            }
            _ => HealthState::Unverified,
        };
        let display_name = if state == HealthState::Healthy {
            result
                .ok()
                .as_ref()
                .and_then(|value| value["displayName"].as_str())
                .map(str::trim)
                .filter(|value| {
                    !value.is_empty() && value.len() <= 160 && !value.chars().any(|character| {
                        character.is_control() || matches!(character,
                            '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                        )
                    })
                })
                .map(str::to_owned)
        } else {
            None
        };
        let health = AccountHealth {
            state,
            display_name,
            checked_at: now_millis(),
        };
        self.apps
            .pin_versions([(app.to_owned(), version.clone())], || {
                self.accounts
                    .save_account_health(&check, &capabilities.binding, &health)
            })??;
        Ok(health)
    }
}

impl HealthCapabilities {
    fn confirm(&self, check: &HealthCheck<'_>) -> Result<()> {
        if self.runtime.apps.active_digest(&self.app)?.as_deref() != Some(&self.version)
            || self.runtime.accounts.health_binding(check)? != self.binding
        {
            return Err(InvocationError::Forbidden);
        }
        Ok(())
    }

    async fn fetch(&self, request: CapabilityRequest) -> Result<Value> {
        let CapabilityRequest::Fetch {
            via:
                Destination::Account {
                    slot,
                    scope,
                    account,
                },
            url,
            init,
        } = request
        else {
            return Err(InvocationError::Forbidden);
        };
        let selected = self.declaration.many.then_some(self.account.as_str());
        if slot != self.slot || scope != self.declaration.scope || account.as_deref() != selected {
            return Err(InvocationError::Forbidden);
        }
        let init = init.unwrap_or(FetchOptions {
            method: None,
            headers: None,
            body: None,
        });
        let method = match init.method.as_deref().unwrap_or("GET") {
            "GET" => Method::GET,
            "HEAD" => Method::HEAD,
            _ => return Err(InvocationError::Forbidden),
        };
        if init.body.is_some() {
            return Err(InvocationError::Forbidden);
        }
        let mut target = Url::parse(&url).map_err(|_| NetworkError::Destination)?;
        let origin = Url::parse(&self.declaration.origin).map_err(|_| NetworkError::Destination)?;
        check_destination(&origin, &target)?;
        let mut headers = HeaderMap::new();
        for (name, value) in init.headers.iter().flatten() {
            let name =
                HeaderName::from_bytes(name.as_bytes()).map_err(|_| NetworkError::Destination)?;
            if !provider_header(name.as_str()) {
                return Err(NetworkError::Destination.into());
            }
            headers.insert(
                name,
                HeaderValue::from_str(value).map_err(|_| NetworkError::Destination)?,
            );
        }
        self.provider_status
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| InvocationError::Forbidden)?;
        let check = HealthCheck {
            app: &self.app,
            actor: &self.caller,
            account: &self.account,
            slot: Slot::for_account(&self.slot, &self.declaration),
            version: &self.version,
        };
        self.confirm(&check)?;
        let pins = [(
            check.slot.binding_key(&self.account),
            self.binding.approval_key.clone(),
        )]
        .into();
        let resolved = self
            .runtime
            .accounts
            .resolve_for_broker(
                &self.runtime.http,
                &self.app,
                AccountCaller::Selected(&self.caller, &pins),
                &check.slot,
                selected,
                Some(&self.binding.approval_key),
            )
            .await
            .inspect_err(|error| match error {
                AccountError::Reconnect => self.provider_status.store(401, Ordering::Release),
                AccountError::ProviderUnavailable => {
                    self.provider_status.store(503, Ordering::Release)
                }
                _ => {}
            })?;
        if !resolved.allows_health_check(&self.declaration, target.as_str(), &init) {
            return Err(InvocationError::Forbidden);
        }
        let secret = resolved.broker_secret();
        let redaction = crate::access::auth_placement::apply_auth(
            &mut target,
            &mut headers,
            self.declaration.authorization.as_deref(),
            self.declaration.placement.as_ref(),
            self.declaration.fields.as_ref(),
            secret,
        )
        .map_err(|_| AccountError::Cipher)?;
        self.confirm(&check)?;
        let response = self
            .runtime
            .http
            .request(&origin, target, method, headers, Vec::new(), 128 * 1024)
            .await
            .inspect_err(|_| self.provider_status.store(503, Ordering::Release))?;
        self.confirm(&check)?;
        let status = provider_status(&response);
        let value = provider_reply(response, &redaction)?;
        self.provider_status.store(status, Ordering::Release);
        Ok(value)
    }
}

impl Capabilities for HealthCapabilities {
    fn call(&self, request: CapabilityRequest) -> CapabilityResult<'_> {
        Box::pin(async move {
            self.fetch(request)
                .await
                .map_err(|_| RunnerError::CapabilityRefused)
        })
    }
}
