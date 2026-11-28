use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering::Relaxed},
};

use cynosure_contract::{
    ContractFuture,
    channel::RunId,
    think::{Metered, Think, ThinkRequest},
    types::Value,
};

#[derive(Default)]
pub(crate) struct Activity {
    pub(crate) mail: Counter,
    pub(crate) reply: Counter,
}

#[derive(Default)]
pub(crate) struct Counter(AtomicUsize);

impl Counter {
    pub(crate) fn begin(&self) -> Active<'_> {
        self.0.fetch_add(1, Relaxed);
        Active { counter: self }
    }

    pub(crate) fn running(&self) -> bool {
        self.0.load(Relaxed) != 0
    }
}

pub(crate) struct Active<'a> {
    counter: &'a Counter,
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.counter.0.fetch_sub(1, Relaxed);
    }
}

// The legacy mail flow calls the executor's generic model directly. Track
// only its actual model calls, excluding time spent waiting for approval.
pub(crate) struct MailThink {
    pub(crate) inner: Arc<dyn Think>,
    pub(crate) activity: Arc<Activity>,
    pub(crate) run_prefix: String,
}

pub(super) fn is_mail_run(prefix: &str, run: &RunId) -> bool {
    run.0
        .strip_prefix(prefix)
        .and_then(|suffix| suffix.strip_prefix(':'))
        .is_some_and(|sequence| sequence.parse::<u64>().is_ok())
}

impl MailThink {
    fn begin(&self, request: &ThinkRequest) -> Option<Active<'_>> {
        is_mail_run(&self.run_prefix, &request.invocation.run).then(|| self.activity.mail.begin())
    }
}

impl Think for MailThink {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            let _activity = self.begin(&request);
            self.inner.think(request).await
        })
    }

    fn think_metered(&self, request: ThinkRequest) -> ContractFuture<'_, Metered> {
        Box::pin(async move {
            let _activity = self.begin(&request);
            self.inner.think_metered(request).await
        })
    }
}
