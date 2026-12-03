import {
  AgentError,
  AgentNotFoundError,
  AuthorizationDeniedError,
  InvalidContentError,
  PrintFailedError,
} from "./errors";
import type { ConnectOptions, Content, Job, PrintOptions, Printer } from "./types";

const POLL_INTERVAL_MS = 500;
/** 轮询时同一任务连续失败多少次后放弃。 */
const MAX_POLL_FAILURES = 5;

interface Pending {
  resolve: (job: Job) => void;
  reject: (err: unknown) => void;
}

type SocketState = "idle" | "connecting" | "open" | "failed";

async function errorFrom(res: Response): Promise<Error> {
  let body: { error?: string; message?: string; path?: string } = {};
  try {
    body = await res.json();
  } catch {
    // 响应体不是 JSON
  }
  const message = body.message ?? `请求失败（HTTP ${res.status}）`;
  if (res.status === 422) return new InvalidContentError(message, body.path);
  return new AgentError(res.status, body.error ?? "http_error", message);
}

async function requestToken(base: string): Promise<string> {
  // 不设超时：要等用户点击授权弹窗。
  let res: Response;
  try {
    res = await fetch(`${base}/v1/auth/request`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: "{}",
    });
  } catch (e) {
    throw new AgentError(0, "network", `无法连接 Agent：${String(e)}`);
  }
  if (res.status === 403 || res.status === 408) throw new AuthorizationDeniedError();
  if (!res.ok) throw await errorFrom(res);
  return ((await res.json()) as { token: string }).token;
}

async function probe(base: string, timeoutMs: number): Promise<string | undefined> {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), timeoutMs);
  try {
    const res = await fetch(`${base}/v1/ping`, { signal: ctrl.signal });
    if (!res.ok) return undefined;
    const body = (await res.json()) as { name?: string; version?: string };
    return body.name === "prt4web" ? String(body.version ?? "") : undefined;
  } catch {
    return undefined;
  } finally {
    clearTimeout(timer);
  }
}

/** 主机名：以点分隔的若干标签，每个标签由字母、数字和连字符组成。 */
const HOSTNAME = /^[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)*$/;

/** 探测本机 Agent 并取得授权令牌。设置了 secureHost 时先尝试 HTTPS。 */
export async function connect(options: ConnectOptions = {}): Promise<Client> {
  const { secureHost } = options;
  if (secureHost !== undefined && (typeof secureHost !== "string" || !HOSTNAME.test(secureHost))) {
    throw new TypeError(
      `secureHost 必须是证书上的域名（例如 "print.example.com"），不能带协议、端口或路径：${JSON.stringify(secureHost)}`,
    );
  }
  const host = options.host ?? "127.0.0.1";
  const ports = options.ports ?? [17521, 17522, 17523];
  const timeoutMs = options.timeoutMs ?? 800;
  const bases: string[] = [];
  if (secureHost !== undefined) {
    for (const port of options.securePorts ?? [17531, 17532, 17533]) {
      bases.push(`https://${secureHost}:${port}`);
    }
  }
  for (const port of ports) bases.push(`http://${host}:${port}`);
  for (const base of bases) {
    const version = await probe(base, timeoutMs);
    if (version === undefined) continue;
    const token = await requestToken(base);
    return new Client(base, version, token);
  }
  throw new AgentNotFoundError();
}

export class Client {
  readonly version: string;
  /** 例如 "http://127.0.0.1:17521" 或 "https://print.example.com:17531"。 */
  private readonly base: string;
  private token: string;
  private readonly listeners = new Set<(job: Job) => void>();
  private readonly pending = new Map<string, Pending>();
  private socket: WebSocket | undefined;
  private socketState: SocketState = "idle";
  private socketReady: Promise<void> | undefined;
  private pollTimer: ReturnType<typeof setInterval> | undefined;
  private readonly failures = new Map<string, number>();
  private closed = false;

  /** @internal 请使用 connect()。 */
  constructor(base: string, version: string, token: string) {
    this.base = base;
    this.version = version;
    this.token = token;
  }

  getPrinters(): Promise<Printer[]> {
    return this.request("GET", "/v1/printers").then((r) => r.json() as Promise<Printer[]>);
  }

  async preview(content: Content): Promise<Blob> {
    const res = await this.request("POST", "/v1/preview", { content });
    const bytes = await res.arrayBuffer();
    return new Blob([bytes], { type: "application/pdf" });
  }

  async print(content: Content, options: PrintOptions = {}): Promise<Job> {
    this.assertOpen();
    const res = await this.request("POST", "/v1/jobs", { content, options });
    const job = (await res.json()) as Job;
    this.assertOpen(); // POST 期间 close() 了：不再建立 WebSocket 或定时器
    if (isTerminal(job)) return settleNow(job);

    const done = new Promise<Job>((resolve, reject) => {
      this.pending.set(job.id, { resolve, reject });
    });
    // 先登记再订阅，订阅完成后补查一次，避免漏掉 POST 与订阅之间到达的状态。
    const ready = this.ensureSocket();
    if (!this.socket) this.ensurePolling(); // 无存活套接字时也要有人轮询
    void ready.then(() => this.refresh(job.id));
    return done;
  }

  on(event: "job", listener: (job: Job) => void): () => void {
    if (event !== "job") throw new Error(`未知事件：${String(event)}`);
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  close(): void {
    this.closed = true;
    this.stopPolling();
    const socket = this.socket;
    this.socket = undefined;
    this.socketState = "failed";
    socket?.close();
    const err = () => new AgentError(0, "closed", "客户端已关闭");
    for (const p of this.pending.values()) p.reject(err());
    this.pending.clear();
    this.failures.clear();
    this.listeners.clear();
  }

  private assertOpen(): void {
    if (this.closed) throw new AgentError(0, "closed", "客户端已关闭");
  }

  private async request(method: string, path: string, body?: unknown): Promise<Response> {
    let res = await this.send(method, path, body);
    if (res.status === 401) {
      this.token = await requestToken(this.base);
      res = await this.send(method, path, body);
    }
    if (!res.ok) throw await errorFrom(res);
    return res;
  }

  private async send(method: string, path: string, body?: unknown): Promise<Response> {
    const headers: Record<string, string> = { Authorization: `Bearer ${this.token}` };
    const init: RequestInit = { method, headers };
    if (body !== undefined) {
      headers["Content-Type"] = "application/json";
      init.body = JSON.stringify(body);
    }
    try {
      return await fetch(`${this.base}${path}`, init);
    } catch (e) {
      throw new AgentError(0, "network", `无法连接 Agent：${String(e)}`);
    }
  }

  private handleJob(job: Job): void {
    for (const l of [...this.listeners]) {
      try {
        l(job);
      } catch {
        // 监听器抛错不能影响 print() 的结算
      }
    }
    if (!isTerminal(job)) return;
    const p = this.pending.get(job.id);
    if (!p) return;
    this.drop(job.id);
    if (job.status === "failed") p.reject(new PrintFailedError(job));
    else p.resolve(job);
  }

  private async refresh(id: string): Promise<void> {
    if (!this.pending.has(id)) return;
    try {
      const res = await this.request("GET", `/v1/jobs/${encodeURIComponent(id)}`);
      const job = (await res.json()) as Job;
      this.failures.delete(id);
      this.handleJob(job);
    } catch (e) {
      // 授权失败、401（重试后）、404 是终局；其余视为暂时性错误，连续失败 N 次后放弃。
      const fatal =
        e instanceof AuthorizationDeniedError ||
        (e instanceof AgentError && (e.status === 401 || e.status === 404));
      const count = (this.failures.get(id) ?? 0) + 1;
      this.failures.set(id, count);
      if (fatal || count >= MAX_POLL_FAILURES) {
        const p = this.pending.get(id);
        this.drop(id);
        p?.reject(e);
      }
    }
  }

  private drop(id: string): void {
    this.pending.delete(id);
    this.failures.delete(id);
    if (this.pending.size === 0) this.stopPolling();
  }

  /**
   * 不变量：没有存活的套接字且有挂起任务 => 轮询在运行。
   * socketReady 只在套接字存活期间被缓存；套接字丢失时一并清除。
   */
  private ensureSocket(): Promise<void> {
    if (this.closed) return Promise.resolve();
    if (this.socketReady) return this.socketReady;
    let ws: WebSocket;
    try {
      ws = new WebSocket(`${this.base.replace(/^http/, "ws")}/v1/ws?token=${this.token}`);
    } catch {
      this.fallBackToPolling();
      return Promise.resolve();
    }
    // 构造期间同步失败（readyState 已是 CLOSING/CLOSED）：处理器还没挂上，这里直接判定。
    if (ws.readyState >= 2) {
      this.fallBackToPolling();
      return Promise.resolve();
    }
    this.socket = ws;
    this.socketState = "connecting";
    const ready = new Promise<void>((resolve) => {
      ws.onopen = () => {
        this.socketState = "open";
        resolve();
      };
      ws.onmessage = (e: MessageEvent) => {
        try {
          const msg = JSON.parse(String(e.data)) as { type?: string; job?: Job };
          if (msg.type === "job" && msg.job) this.handleJob(msg.job);
        } catch {
          // 忽略无法解析的消息
        }
      };
      const lost = () => {
        if (this.closed || this.socket !== ws) return; // 已关闭或是过期的套接字
        this.fallBackToPolling();
        resolve();
      };
      ws.onerror = lost;
      ws.onclose = lost;
    });
    this.socketReady = ready;
    return ready;
  }

  /** 套接字丢失：清掉缓存（下一次 print() 会重连），并保证挂起任务有人轮询。 */
  private fallBackToPolling(): void {
    this.socketState = "failed";
    this.socket = undefined;
    this.socketReady = undefined;
    this.ensurePolling();
  }

  private ensurePolling(): void {
    if (this.closed || this.pollTimer || this.pending.size === 0) return;
    this.pollTimer = setInterval(() => {
      for (const id of [...this.pending.keys()]) void this.refresh(id);
    }, POLL_INTERVAL_MS);
  }

  private stopPolling(): void {
    if (this.pollTimer) clearInterval(this.pollTimer);
    this.pollTimer = undefined;
  }
}

function isTerminal(job: Job): boolean {
  return job.status === "done" || job.status === "failed";
}

function settleNow(job: Job): Job {
  if (job.status === "failed") throw new PrintFailedError(job);
  return job;
}

/** 把图片网址转成模板可用的 data URL（在浏览器里 fetch）。 */
export async function toDataUrl(url: string): Promise<string> {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`图片下载失败（HTTP ${res.status}）：${url}`);
  const bytes = new Uint8Array(await res.arrayBuffer());
  const type = res.headers.get("content-type") ?? "application/octet-stream";
  let bin = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return `data:${type};base64,${btoa(bin)}`;
}
