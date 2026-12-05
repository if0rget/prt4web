//! 打印任务：排队、生成 PDF、交给打印后端，并广播每次状态变化。

use crate::HtmlRenderer;
use prt_core::{Content, Orientation};
use prt_print::{CancelFlag, PrintBackend, PrintOptions};
use prt_render::RenderError;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;

/// 同时执行（生成 PDF + 交给后端）的任务数上限。
pub const MAX_RUNNING: usize = 2;
/// 未结束（排队中或执行中）的任务数上限，超过时拒绝新任务。
pub const MAX_UNFINISHED: usize = 100;
/// 内存中最多保留的任务数，超过时丢弃最早的已结束任务。
pub const MAX_KEPT: usize = 200;
/// 状态广播的缓冲条数。
const EVENT_CAPACITY: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobStatus {
    Queued,
    Rendering,
    Printing,
    Done,
    Failed,
}

impl JobStatus {
    fn is_finished(self) -> bool {
        matches!(self, JobStatus::Done | JobStatus::Failed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub status: JobStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 任务完成了，但有需要用户知道的情况（例如打印机没有用请求的纸张）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// 一次状态变化，带任务所属的来源，供 WebSocket 按来源过滤。
#[derive(Debug, Clone)]
pub struct JobEvent {
    pub origin: String,
    pub job: Job,
}

/// 要打印的内容与选项（已校验）。
pub struct PrintWork {
    pub content: Content,
    pub printer: Option<String>,
    pub copies: u32,
}

/// 未结束的任务太多。
#[derive(Debug)]
pub struct Busy;

struct Entry {
    origin: String,
    job: Job,
}

struct Queued {
    id: String,
    work: PrintWork,
}

#[derive(Default)]
struct Inner {
    jobs: HashMap<String, Entry>,
    /// 任务按创建先后排列，用于淘汰最早的任务。
    order: VecDeque<String>,
    /// 等待执行的任务，先进先出。
    queue: VecDeque<Queued>,
    running: usize,
}

/// 任务表与执行调度。全局最多 [`MAX_RUNNING`] 个任务同时执行，其余按提交顺序排队。
pub struct JobStore {
    inner: Mutex<Inner>,
    events: broadcast::Sender<JobEvent>,
    backend: Arc<dyn PrintBackend>,
    html: Arc<dyn HtmlRenderer>,
    render_timeout: Duration,
    print_timeout: Duration,
}

impl JobStore {
    pub fn new(
        backend: Arc<dyn PrintBackend>,
        html: Arc<dyn HtmlRenderer>,
        render_timeout: Duration,
        print_timeout: Duration,
    ) -> Self {
        Self {
            inner: Mutex::default(),
            events: broadcast::channel(EVENT_CAPACITY).0,
            backend,
            html,
            render_timeout,
            print_timeout,
        }
    }

    /// 同样依赖、新的生成 PDF 时限的空任务表。
    pub(crate) fn with_render_timeout(&self, timeout: Duration) -> Self {
        Self::new(
            self.backend.clone(),
            self.html.clone(),
            timeout,
            self.print_timeout,
        )
    }

    /// 同样依赖、新的打印时限的空任务表。
    pub(crate) fn with_print_timeout(&self, timeout: Duration) -> Self {
        Self::new(
            self.backend.clone(),
            self.html.clone(),
            self.render_timeout,
            timeout,
        )
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // 持锁期间不会 panic 出半截状态，中毒时继续使用内部数据即可。
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 订阅所有来源的状态变化。
    pub fn subscribe(&self) -> broadcast::Receiver<JobEvent> {
        self.events.subscribe()
    }

    /// 某个来源的任务；不存在或属于别的来源时返回 `None`。
    pub fn get(&self, origin: &str, id: &str) -> Option<Job> {
        self.lock()
            .jobs
            .get(id)
            .filter(|e| e.origin == origin)
            .map(|e| e.job.clone())
    }

    /// 登记一个新任务（状态 `queued`）并安排执行。返回的任务一定是 `queued`。
    pub fn submit(self: &Arc<Self>, origin: &str, work: PrintWork) -> Result<Job, Busy> {
        let job = {
            let mut inner = self.lock();
            if inner.queue.len() + inner.running >= MAX_UNFINISHED {
                return Err(Busy);
            }
            let id = uuid::Uuid::new_v4().to_string();
            let job = Job {
                id: id.clone(),
                status: JobStatus::Queued,
                error: None,
                warning: None,
            };
            inner.jobs.insert(
                id.clone(),
                Entry {
                    origin: origin.to_string(),
                    job: job.clone(),
                },
            );
            inner.order.push_back(id.clone());
            inner.queue.push_back(Queued { id, work });
            evict(&mut inner);
            job
        };
        self.dispatch();
        Ok(job)
    }

    /// 在名额允许时按先后顺序启动排队的任务。
    fn dispatch(self: &Arc<Self>) {
        let mut start = Vec::new();
        {
            let mut inner = self.lock();
            while inner.running < MAX_RUNNING {
                let Some(next) = inner.queue.pop_front() else {
                    break;
                };
                inner.running += 1;
                start.push(next);
            }
        }
        for queued in start {
            tokio::spawn(self.clone().run(queued));
        }
    }

    /// 执行一个任务。执行过程放在单独的任务里，即使其中 panic 也会把任务标成失败并归还名额。
    async fn run(self: Arc<Self>, queued: Queued) {
        let id = queued.id.clone();
        let store = self.clone();
        let outcome = tokio::spawn(async move { store.execute(queued).await }).await;
        if outcome.is_err() {
            self.set(
                &id,
                JobStatus::Failed,
                Some("执行任务时发生内部错误".into()),
            );
        }
        self.lock().running -= 1;
        self.dispatch();
    }

    async fn execute(&self, queued: Queued) {
        let Queued { id, work } = queued;
        self.set(&id, JobStatus::Rendering, None);
        let (page_width_mm, page_height_mm) = page_size_mm(&work.content);
        let pdf = match render(work.content, self.html.clone(), self.render_timeout).await {
            Ok(pdf) => pdf,
            Err(e) => return self.set(&id, JobStatus::Failed, Some(e.to_string())),
        };
        self.set(&id, JobStatus::Printing, None);
        let opts = PrintOptions {
            printer: work.printer,
            copies: work.copies,
            page_width_mm,
            page_height_mm,
        };
        let backend = self.backend.clone();
        let cancel = CancelFlag::new();
        let flag = cancel.clone();
        let printing = tokio::task::spawn_blocking(move || backend.submit(&pdf, &opts, &flag));
        // 超时即撤销：任务标成失败的同时设置撤销标志，后端在下一个检查点停下（Windows：下一页开始前或结束文档前，
        // 未完成的文档被 AbortDoc 丢弃）。卡在系统调用里的阻塞线程仍要等它自己返回，结果被丢弃，名额立即归还。
        // CUPS 后端不检查撤销（`lp` 一次交出整份文件，有自己的时限）。
        match tokio::time::timeout(self.print_timeout, printing).await {
            Ok(Ok(Ok(submitted))) => {
                if let Some(w) = &submitted.warning {
                    eprintln!("打印任务 {id}（队列任务号 {}）：{w}", submitted.job_id);
                }
                self.update(&id, JobStatus::Done, None, submitted.warning)
            }
            Ok(Ok(Err(e))) => self.set(&id, JobStatus::Failed, Some(e.to_string())),
            Ok(Err(_)) => self.set(&id, JobStatus::Failed, Some("打印时发生内部错误".into())),
            Err(_) => {
                cancel.cancel();
                self.set(
                    &id,
                    JobStatus::Failed,
                    Some(format!(
                        "打印超时：打印后端 {} 秒内没有完成，已请求撤销；已经交给系统打印队列的内容可能仍会打印出来，重试前请先确认是否已经出纸",
                        self.print_timeout.as_secs_f32()
                    )),
                )
            }
        }
    }

    /// 更新状态并广播。已结束的任务不再改动。
    fn set(&self, id: &str, status: JobStatus, error: Option<String>) {
        self.update(id, status, error, None)
    }

    fn update(&self, id: &str, status: JobStatus, error: Option<String>, warning: Option<String>) {
        let event = {
            let mut inner = self.lock();
            let Some(entry) = inner.jobs.get_mut(id) else {
                return;
            };
            if entry.job.status.is_finished() {
                return;
            }
            entry.job.status = status;
            entry.job.error = error;
            entry.job.warning = warning;
            JobEvent {
                origin: entry.origin.clone(),
                job: entry.job.clone(),
            }
        };
        // 没有订阅者时发送失败，忽略即可。
        let _ = self.events.send(event);
    }
}

/// 超过 [`MAX_KEPT`] 时丢弃最早的已结束任务。未结束的任务最多 [`MAX_UNFINISHED`] 个，
/// 少于 [`MAX_KEPT`]，所以总能找到可丢弃的任务。
fn evict(inner: &mut Inner) {
    while inner.jobs.len() > MAX_KEPT {
        let Some(pos) = inner.order.iter().position(|id| {
            inner
                .jobs
                .get(id)
                .is_some_and(|e| e.job.status.is_finished())
        }) else {
            return;
        };
        if let Some(id) = inner.order.remove(pos) {
            inner.jobs.remove(&id);
        }
    }
}

/// 纸张尺寸（mm），横向时宽高互换。
pub fn page_size_mm(content: &Content) -> (f32, f32) {
    match content {
        Content::Template { template } => template.page.size_mm(),
        Content::Html { page, .. } => match page.orientation {
            Orientation::Portrait => (page.width, page.height),
            Orientation::Landscape => (page.height, page.width),
        },
    }
}

/// 生成 PDF 失败的原因。`Display` 是给用户看的中文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderFailure {
    /// 渲染器报告的错误。
    Failed(String),
    /// 内容本身画不出来（图片损坏、条码无法编码等），是调用方的问题。
    Invalid(String),
    /// 渲染过程 panic，不向外透露细节。
    Panicked,
    /// 超过时限。
    TimedOut(Duration),
}

impl std::fmt::Display for RenderFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenderFailure::Failed(m) | RenderFailure::Invalid(m) => {
                write!(f, "生成 PDF 失败：{m}")
            }
            RenderFailure::Panicked => write!(f, "生成 PDF 时发生内部错误"),
            RenderFailure::TimedOut(t) => {
                write!(f, "生成 PDF 超时：{} 秒内没有完成", t.as_secs_f32())
            }
        }
    }
}

/// 离开作用域时撤销任务（例如预览请求的客户端断开）。
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// 生成 PDF：模板在阻塞线程里渲染，HTML 交给 [`HtmlRenderer`]（放在单独的任务里，panic 不会波及调用方）。
/// 超过 `timeout` 时放弃等待；HTML 渲染任务会被撤销，阻塞线程里的模板渲染无法撤销，其结果被丢弃。
pub async fn render(
    content: Content,
    html: Arc<dyn HtmlRenderer>,
    timeout: Duration,
) -> Result<Vec<u8>, RenderFailure> {
    let result = match content {
        Content::Template { template } => {
            let task = tokio::task::spawn_blocking(move || {
                prt_render::render_pdf(&template).map_err(|e| match e {
                    RenderError::Image(_) | RenderError::Barcode(_) => {
                        RenderFailure::Invalid(e.to_string())
                    }
                    _ => RenderFailure::Failed(e.to_string()),
                })
            });
            tokio::time::timeout(timeout, task).await
        }
        Content::Html { html: source, page } => {
            let mut task = AbortOnDrop(tokio::spawn(async move {
                html.html_to_pdf(&source, &page)
                    .await
                    .map_err(RenderFailure::Failed)
            }));
            tokio::time::timeout(timeout, &mut task.0).await
        }
    };
    match result {
        Ok(Ok(Ok(pdf))) => Ok(pdf),
        Ok(Ok(Err(e))) => Err(e),
        Ok(Err(_)) => Err(RenderFailure::Panicked),
        Err(_) => Err(RenderFailure::TimedOut(timeout)),
    }
}
