//! AI 請求排程：debounce、新請求取消舊請求、逾時丟棄。
//!
//! 在外殼提供的 tokio runtime 上非同步執行，按鍵路徑只呼叫 [`Scheduler::schedule`]
//! （只是 spawn，不等待）。結果經 callback 交回，並附上 generation：abort 與送出之間可能有競爭，
//! 呼叫端要忽略不是最新一代的結果。

use std::sync::Arc;
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::task::JoinHandle;

use super::{AiError, AiProvider, CompletionRequest, Suggestion};

/// 結果 callback：`(generation, 結果)`。在 runtime 的工作執行緒上呼叫，外殼要自行轉回主執行緒。
pub type OnResult = Arc<dyn Fn(u64, Result<Vec<Suggestion>, AiError>) + Send + Sync>;

pub struct Scheduler {
    runtime: Handle,
    provider: Arc<dyn AiProvider>,
    debounce: Duration,
    timeout: Duration,
    on_result: OnResult,
    current: Option<JoinHandle<()>>,
}

impl Scheduler {
    pub fn new(
        runtime: Handle,
        provider: Arc<dyn AiProvider>,
        debounce: Duration,
        timeout: Duration,
        on_result: OnResult,
    ) -> Self {
        Self {
            runtime,
            provider,
            debounce,
            timeout,
            on_result,
            current: None,
        }
    }

    /// 取消進行中的請求，等 debounce 後送出新請求。逾時會回報 [`AiError::Timeout`]。
    pub fn schedule(&mut self, generation: u64, req: CompletionRequest) {
        self.cancel();
        let provider = self.provider.clone();
        let on_result = self.on_result.clone();
        let (debounce, timeout) = (self.debounce, self.timeout);
        self.current = Some(self.runtime.spawn(async move {
            tokio::time::sleep(debounce).await;
            let result = tokio::time::timeout(timeout, provider.complete(req))
                .await
                .unwrap_or(Err(AiError::Timeout));
            on_result(generation, result);
        }));
    }

    /// 取消進行中（含 debounce 等待中）的請求。
    pub fn cancel(&mut self) {
        if let Some(h) = self.current.take() {
            h.abort();
        }
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::mock::MockProvider;
    use crate::config::LengthPref;
    use std::sync::Mutex;

    type Log = Arc<Mutex<Vec<(u64, Result<Vec<Suggestion>, AiError>)>>>;

    fn req(preedit: &str) -> CompletionRequest {
        CompletionRequest {
            context: String::new(),
            preedit: preedit.into(),
            n: 3,
            length: LengthPref::Balanced,
            examples: Vec::new(),
        }
    }

    fn setup(provider: MockProvider) -> (Scheduler, Log, Arc<Mutex<Vec<CompletionRequest>>>) {
        let log: Log = Arc::default();
        let calls = provider.calls.clone();
        let sink = log.clone();
        let s = Scheduler::new(
            Handle::current(),
            Arc::new(provider),
            Duration::from_millis(300),
            Duration::from_millis(1000),
            Arc::new(move |g, r| sink.lock().unwrap().push((g, r))),
        );
        (s, log, calls)
    }

    async fn advance(ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn waits_for_debounce() {
        let (mut s, log, calls) = setup(MockProvider::new(100, &["好"]));
        s.schedule(1, req("a"));
        advance(299).await;
        assert!(calls.lock().unwrap().is_empty());
        advance(2).await;
        assert_eq!(calls.lock().unwrap().len(), 1);
        advance(100).await;
        assert_eq!(
            *log.lock().unwrap(),
            vec![(1, Ok(vec![Suggestion::new("好")]))]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn new_input_restarts_debounce() {
        let (mut s, log, calls) = setup(MockProvider::new(100, &["好"]));
        s.schedule(1, req("a"));
        advance(200).await;
        s.schedule(2, req("ab"));
        advance(200).await;
        assert!(calls.lock().unwrap().is_empty());
        advance(500).await;
        assert_eq!(*calls.lock().unwrap(), vec![req("ab")]);
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].0, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn new_input_cancels_in_flight_request() {
        let (mut s, log, calls) = setup(MockProvider::new(500, &["好"]));
        s.schedule(1, req("a"));
        advance(400).await; // 已送出，等待回應中
        assert_eq!(calls.lock().unwrap().len(), 1);
        s.schedule(2, req("ab"));
        advance(2000).await;
        assert_eq!(calls.lock().unwrap().len(), 2);
        let gens: Vec<u64> = log.lock().unwrap().iter().map(|(g, _)| *g).collect();
        assert_eq!(gens, [2]);
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_drops_pending_request() {
        let (mut s, log, calls) = setup(MockProvider::new(100, &["好"]));
        s.schedule(1, req("a"));
        s.cancel();
        advance(2000).await;
        assert!(calls.lock().unwrap().is_empty());
        assert!(log.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn slow_provider_times_out() {
        let (mut s, log, _) = setup(MockProvider::new(5000, &["好"]));
        s.schedule(1, req("a"));
        advance(300 + 1001).await;
        assert_eq!(*log.lock().unwrap(), vec![(1, Err(AiError::Timeout))]);
    }
}
