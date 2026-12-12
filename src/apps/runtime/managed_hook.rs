use crate::jobs::{
    JobError, JobStore,
    managed_hooks::{HookStatus, ManagedHook},
};
use crate::runner::WebhookDefinition;

use super::*;

pub(crate) enum HookAction {
    Register,
    Unregister,
    Handle(Value),
}

impl HookAction {
    fn status(&self) -> HookStatus {
        match self {
            Self::Register => HookStatus::Registering,
            Self::Unregister => HookStatus::Removing,
            Self::Handle(_) => HookStatus::Active,
        }
    }

    fn command(self, data: Value) -> Value {
        match self {
            Self::Register => json!({"action":"register","data":data}),
            Self::Unregister => json!({"action":"unregister","data":data}),
            Self::Handle(request) => json!({"action":"handle","data":data,"request":request}),
        }
    }
}

#[derive(Clone)]
pub(super) struct HookLease {
    jobs: JobStore,
    hook: ManagedHook,
    handling: bool,
    transaction: Arc<tokio::sync::OnceCell<Arc<InvocationTransaction>>>,
}

impl HookLease {
    pub(super) async fn transaction(
        &self,
        runtime: &AppRuntime,
    ) -> Result<Arc<InvocationTransaction>> {
        let opened = self
            .transaction
            .get_or_try_init(|| async {
                let (store, app, version) = (
                    runtime.apps.clone(),
                    self.hook.app.clone(),
                    self.hook.version.clone(),
                );
                let transaction = tokio::task::spawn_blocking(move || {
                    InvocationTransaction::begin(&store, &app, &version, None)
                })
                .await
                .map_err(|_| StoreError::Invalid("webhook transaction"))??;
                Ok::<_, InvocationError>(Arc::new(transaction))
            })
            .await?;
        Ok(opened.clone())
    }

    pub(super) fn confirm(
        &self,
        runtime: &AppRuntime,
        caller: &InvokeAs,
        manifest: &Manifest,
    ) -> Result<()> {
        let hook = &self.hook;
        let latest = self
            .jobs
            .managed_hook(&hook.app, &hook.id)
            .map_err(hook_error)?;
        if latest.status != hook.status || latest.version != hook.version {
            return Err(InvocationError::Forbidden);
        }
        let slot = managed_slot(manifest, &hook.slot)?;
        runtime.accounts.workflow_approval_key(
            &hook.app,
            caller.account_caller(),
            &slot,
            &hook.account,
        )?;
        if hook.status != HookStatus::Removing {
            runtime.apps.require_active(&hook.app, &hook.version)?;
        }
        Ok(())
    }

    pub(super) fn check(&self, request: &CapabilityRequest) -> Result<()> {
        let allowed = match request {
            CapabilityRequest::Fetch {
                via: Destination::Account { slot, .. },
                ..
            } => *slot == self.hook.slot,
            _ => self.handling,
        };
        allowed.then_some(()).ok_or(InvocationError::Forbidden)
    }

    pub(super) fn allows_header(&self, name: &str, value: &str) -> bool {
        name == "idempotency-key" && value == self.hook.id
    }
}

impl AppRuntime {
    pub(crate) fn managed_hook_manifest(&self, app: &str, version: &str) -> Result<Manifest> {
        Ok(self.apps.manifest_at(app, version)?)
    }

    pub(crate) fn reconcile_hook_version(
        &self,
        jobs: &JobStore,
        hook: ManagedHook,
    ) -> Result<ManagedHook> {
        let active = self
            .apps
            .active_digest(&hook.app)?
            .ok_or(InvocationError::Undeployed)?;
        if active == hook.version {
            return Ok(hook);
        }
        let stored = self.managed_hook_manifest(&hook.app, &hook.version)?;
        let current = self.managed_hook_manifest(&hook.app, &active)?;
        let old_slot = managed_slot(&stored, &hook.slot)?;
        let slot = managed_slot(&current, &hook.slot)?;
        if old_slot.provider != slot.provider
            || old_slot.scope != slot.scope
            || stored.webhooks.get(&hook.name) != current.webhooks.get(&hook.name)
        {
            return Err(StoreError::StaleVersion.into());
        }
        match jobs.managed_version(&hook, &active) {
            Ok(updated) => Ok(updated),
            Err(JobError::Conflict) => {
                let updated = jobs.managed_hook(&hook.app, &hook.id).map_err(hook_error)?;
                if updated.version == active && updated.status == hook.status {
                    Ok(updated)
                } else {
                    Err(InvocationError::Forbidden)
                }
            }
            Err(error) => Err(hook_error(error)),
        }
    }

    pub(crate) async fn invoke_managed_hook(
        &self,
        jobs: JobStore,
        hook: ManagedHook,
        action: HookAction,
        data: Value,
    ) -> Result<Value> {
        if hook.status != action.status() {
            return Err(InvocationError::Forbidden);
        }
        let build = self.workerd_build(&hook.app, &hook.version)?;
        let manifest = build.manifest();
        let definition = manifest
            .webhooks
            .get(&hook.name)
            .ok_or(InvocationError::Forbidden)?;
        if definition.account != hook.slot {
            return Err(InvocationError::Forbidden);
        }
        let caller = if hook.subject.is_empty() {
            InvokeAs::Background
        } else {
            InvokeAs::ScheduledUser(Principal::new(hook.subject.clone()))
        };
        let handling = matches!(&action, HookAction::Handle(_));
        let lease = HookLease {
            jobs,
            hook: hook.clone(),
            handling,
            transaction: Arc::default(),
        };
        lease.confirm(self, &caller, manifest)?;
        let span = self.activity.as_ref().map(|activity| {
            activity.start(
                &hook.app,
                &format!("webhook:{}", hook.name),
                "job",
                &hook.version,
                caller.principal().map(Principal::subject),
                None,
            )
        });
        let context = Arc::new(ApplicationContext {
            approved_bindings: Some([(hook.slot.clone(), hook.account.clone())].into()),
            events: Mutex::new(PendingEvents {
                records: Vec::new(),
                accounts: [EventAccountBinding {
                    account: hook.account.clone(),
                    slot: hook.slot.clone(),
                    personal: !hook.subject.is_empty(),
                }]
                .into(),
            }),
            trace: span.as_ref().map(crate::activity::Span::recorder),
            authority: ExecutionAuthority::ManagedWebhook(lease.clone()),
            ..ApplicationContext::new(
                self,
                hook.app.clone(),
                hook.version.clone(),
                hook.name.clone(),
                false,
                manifest.clone(),
                caller.clone(),
            )
        });
        let invocation = action.command(data);
        let register = invocation["action"] == "register";
        let result = async {
            let result = self
                .runner
                .execute(
                    &build,
                    Invocation::Webhook(&hook.name, invocation),
                    Some((caller.runner_caller(&hook.app), context.clone())),
                    None,
                )
                .await?;
            context.confirm()?;
            if register {
                validate_schema(&definition.state, &result)?;
            }
            if handling {
                let accepted = result["status"]
                    .as_u64()
                    .is_some_and(|status| (200..300).contains(&status));
                let emitted = !context
                    .events
                    .lock()
                    .map_err(|_| StoreError::Invalid("event buffer"))?
                    .records
                    .is_empty();
                if accepted && (lease.transaction.get().is_some() || emitted) {
                    let transaction = lease.transaction(self).await?;
                    tokio::task::spawn_blocking(move || context.commit(&transaction, &Value::Null))
                        .await
                        .map_err(|_| StoreError::Invalid("webhook commit"))??;
                }
            }
            Ok(result)
        }
        .await;
        if let Some(span) = span {
            span.finish(result.is_ok()).await;
        }
        result
    }
}

pub(crate) fn managed_slot<'a>(manifest: &'a Manifest, name: &'a str) -> Result<Slot<'a>> {
    let slot = manifest
        .accounts
        .get(name)
        .filter(|slot| !slot.many)
        .ok_or(InvocationError::Forbidden)?;
    Ok(Slot {
        name,
        provider: slot.provider(),
        many: false,
        scope: match slot.scope {
            AccountScope::App => SlotScope::App,
            AccountScope::Personal => SlotScope::Personal,
        },
    })
}

pub(crate) fn managed_definition<'a>(
    manifest: &'a Manifest,
    name: &str,
) -> Result<&'a WebhookDefinition> {
    manifest
        .webhooks
        .get(name)
        .ok_or(InvocationError::Forbidden)
}

fn hook_error(error: JobError) -> InvocationError {
    match error {
        JobError::NotFound | JobError::Conflict => InvocationError::Forbidden,
        _ => StoreError::Invalid("managed webhook store").into(),
    }
}
