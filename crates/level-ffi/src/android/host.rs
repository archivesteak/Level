//! Calls from Rust threads into the Kotlin SDK: the OkHttp tile fetcher and the event waker.

use std::collections::HashMap;
use std::sync::Arc;

use jni::objects::{JObject, JValue};
use jni::refs::Global;
use jni::{JavaVM, jni_sig, jni_str};
use level::{FetchCompletion, FetchRequest, FetchResult, Fetcher, RequestId};
use parking_lot::Mutex;

/// Runs `f` with a JNI env on the current thread, attaching it permanently if needed (cheap after the first call).
fn with_env(f: impl FnOnce(&mut jni::Env) -> jni::errors::Result<()>) {
    let result = JavaVM::singleton().and_then(|vm| vm.attach_current_thread(f));
    if let Err(e) = result {
        log::error!("JNI call failed: {e}");
    }
}

/// Fetches through the Kotlin `com.monogon.level.internal.TileFetcher` (OkHttp).
pub struct JavaFetcher {
    fetcher: Global<JObject<'static>>,
    pending: Mutex<HashMap<RequestId, FetchCompletion>>,
}

impl JavaFetcher {
    pub fn new(fetcher: Global<JObject<'static>>) -> Arc<Self> {
        Arc::new(Self { fetcher, pending: Mutex::new(HashMap::new()) })
    }

    /// Called from `Native.fetchComplete`.
    pub fn complete(&self, id: RequestId, result: FetchResult) {
        if let Some(completion) = self.pending.lock().remove(&id) {
            completion.complete(result);
        }
    }
}

impl Fetcher for JavaFetcher {
    fn fetch(&self, request: FetchRequest, completion: FetchCompletion) {
        self.pending.lock().insert(request.id, completion);
        with_env(|env| {
            let url = env.new_string(&request.url)?;
            env.call_method(
                self.fetcher.as_obj(),
                jni_str!("fetch"),
                jni_sig!("(JLjava/lang/String;I)V"),
                &[JValue::Long(request.id as i64), JValue::Object(&url), JValue::Int(request.priority)],
            )?;
            Ok(())
        });
    }

    fn cancel(&self, id: RequestId) {
        with_env(|env| {
            env.call_method(self.fetcher.as_obj(), jni_str!("cancel"), jni_sig!("(J)V"), &[JValue::Long(id as i64)])?;
            Ok(())
        });
    }
}

/// Calls `Runnable.run()` on the Kotlin waker, which posts an event drain to the main thread.
pub fn waker(runnable: Global<JObject<'static>>) -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(move || {
        with_env(|env| {
            env.call_method(runnable.as_obj(), jni_str!("run"), jni_sig!("()V"), &[])?;
            Ok(())
        });
    })
}
