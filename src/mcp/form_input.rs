use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak},
};

use rmcp::{
    RoleServer,
    model::{ElicitRequestParams, ElicitationAction},
    service::{ElicitationMode, Peer, RequestContext},
};

use crate::access::{Principal, random_secret};
use crate::elicitation::{Answer, FormDelivery, FormError, INPUT_TIMEOUT, Prompt, WaitForInput};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;

struct Native(Peer<RoleServer>);

pub(super) fn native(context: &RequestContext<RoleServer>) -> Option<Arc<dyn FormDelivery>> {
    context
        .peer
        .supported_elicitation_modes()
        .contains(&ElicitationMode::Form)
        .then(|| Arc::new(Native(context.peer.clone())) as Arc<dyn FormDelivery>)
}

impl FormDelivery for Native {
    fn ask(&self, prompt: Prompt) -> WaitForInput<'_> {
        Box::pin(async move {
            let schema = prompt.wire_schema()?;
            let result = self
                .0
                .create_elicitation_with_timeout(
                    ElicitRequestParams::FormElicitationParams {
                        meta: None,
                        message: prompt.message,
                        requested_schema: schema,
                    },
                    Some(INPUT_TIMEOUT.saturating_sub(std::time::Duration::from_secs(1))),
                )
                .await
                .map_err(|_| FormError::Interrupted)?;
            match result.action {
                ElicitationAction::Accept => result
                    .content
                    .map(|content| Answer::Accept { content })
                    .ok_or(FormError::InvalidResponse),
                ElicitationAction::Decline => Ok(Answer::Decline),
                ElicitationAction::Cancel => Ok(Answer::Cancel),
                _ => Err(FormError::InvalidResponse),
            }
        })
    }
}

#[derive(Default)]
pub(super) struct BrowserForms(Mutex<BTreeMap<String, Weak<Browser>>>);

struct Browser {
    owner: Principal,
    slot: PromptSlot,
}

pub(super) type PromptSlot = Mutex<Option<Pending>>;

pub(super) struct Pending {
    pub(super) id: String,
    pub(super) prompt: Prompt,
    pub(super) answer: oneshot::Sender<Result<Answer, FormError>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BrowserAnswer {
    prompt_id: String,
    response: Answer,
}

impl BrowserForms {
    pub(super) fn start(
        &self,
        id: &str,
        owner: &Principal,
    ) -> Result<Arc<dyn FormDelivery>, StatusCode> {
        if !matches!(id.len(), 32 | 64) || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(StatusCode::BAD_REQUEST);
        }
        if !owner.same_browser_session(owner) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let mut forms = self.0.lock().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        forms.retain(|_, form| form.strong_count() > 0);
        if forms.contains_key(id) {
            return Err(StatusCode::CONFLICT);
        }
        if forms.len() >= 32 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let browser = Arc::new(Browser {
            owner: owner.clone(),
            slot: PromptSlot::default(),
        });
        forms.insert(id.into(), Arc::downgrade(&browser));
        Ok(browser)
    }

    pub(super) fn view(&self, id: &str, owner: &Principal) -> Result<Value, StatusCode> {
        let browser = self.find(id, owner)?;
        let pending = browser
            .slot
            .lock()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        Ok(
            json!({"prompt":pending.as_ref().map(|pending| json!({"id":pending.id,"form":pending.prompt}))}),
        )
    }

    pub(super) fn submit(
        &self,
        id: &str,
        owner: &Principal,
        answer: BrowserAnswer,
    ) -> Result<(), StatusCode> {
        let browser = self.find(id, owner)?;
        let mut pending = browser
            .slot
            .lock()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let current = pending
            .as_ref()
            .filter(|current| current.id == answer.prompt_id)
            .ok_or(StatusCode::CONFLICT)?;
        current
            .prompt
            .check(&answer.response)
            .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
        let current = pending.take().ok_or(StatusCode::CONFLICT)?;
        current
            .answer
            .send(Ok(answer.response))
            .map_err(|_| StatusCode::CONFLICT)
    }

    fn find(&self, id: &str, owner: &Principal) -> Result<Arc<Browser>, StatusCode> {
        self.0
            .lock()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .get(id)
            .and_then(Weak::upgrade)
            .filter(|browser| browser.owner.same_browser_session(owner))
            .ok_or(StatusCode::NOT_FOUND)
    }
}

struct Reset<'a> {
    slot: &'a PromptSlot,
    id: String,
    notify: &'a (dyn Fn(Option<&Pending>) + Sync),
}

impl Drop for Reset<'_> {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.slot.lock()
            && pending
                .as_ref()
                .is_some_and(|pending| pending.id == self.id)
        {
            pending.take();
            (self.notify)(None);
        }
    }
}

pub(super) async fn ask(
    slot: &PromptSlot,
    prompt: Prompt,
    notify: impl Fn(Option<&Pending>) + Sync,
) -> Result<Answer, FormError> {
    let id = random_secret().map_err(|_| FormError::Unavailable)?;
    let (answer, response) = oneshot::channel();
    {
        let mut pending = slot.lock().map_err(|_| FormError::Unavailable)?;
        if pending.is_some() {
            return Err(FormError::Unavailable);
        }
        *pending = Some(Pending {
            id: id.clone(),
            prompt,
            answer,
        });
        notify(pending.as_ref());
    }
    let _reset = Reset {
        slot,
        id,
        notify: &notify,
    };
    response.await.map_err(|_| FormError::Interrupted)?
}

impl FormDelivery for Browser {
    fn ask(&self, prompt: Prompt) -> WaitForInput<'_> {
        Box::pin(ask(&self.slot, prompt, |_| {}))
    }
}
