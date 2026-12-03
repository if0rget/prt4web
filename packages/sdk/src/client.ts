import {
  AgentError,
  AgentNotFoundError,
  AuthorizationDeniedError,
  InvalidContentError,
  PrintFailedError,
} from "./errors";
import type { ConnectOptions, Content, Job, PrintOptions, Printer } from "./types";

const POLL_INTERVAL_MS = 500;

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

/** 探测本机 Agent 并取得授权令牌。 */
export async function connect(options: ConnectOptions = {}): Promise<Client> {
  const host = options.host ?? "127.0.0.1";
  const ports = options.ports ?? [17521, 17522, 17523];
  const timeoutMs = options.timeoutMs ?? 800;
  for (const port of ports) {
    const hostPort = `${host}:${port}`;
    const version = await probe(`http://${hostPort}`, timeoutMs);
    if (version === undefined) continue;
    const token = await requestToken(`http://${hostPort}`);
    return new Client(hostPort, version, token);
  }
  throw new AgentNotFoundError();
}

export class Client {
  readonly version: string;
  private readonly hostPort: string;
  private token: string;
  private readonly listeners = new Set<(job: Job) => void>();
  private readonly pending = new Map<string, Pending>();
  private socket: WebSocket | undefined;
  private socketState: SocketState = "idle";
  private socketReady: Promise<void> | undefined;
  private pollTimer: ReturnType<typeof setInterval> | undefined;
  private closed = false;

  /** @internal 请使用 connect()。 */
  constructor(hostPort: string, version: string, token: string) {
    this.hostPort = hostPort;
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
    if (isTerminal(job)) return settleNow(job);

    const done = new Promise<Job>((resolve, reject) => {
      this.pending.set(job.id, { resolve, reject });
    });
    // 先登记再订阅，订阅完成后补查一次，避免漏掉 POST 与订阅之间到达的状态。
    void this.ensureSocket().then(() => this.refresh(job.id));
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
    this.listeners.clear();
  }

  private assertOpen(): void {
    if (this.closed) throw new AgentError(0, "closed", "客户端已关闭");
  }

  private async request(method: string, path: string, body?: unknown): Promise<Response> {
    let res = await this.send(method, path, body);
    if (res.status === 401) {
      this.token = await requestToken(`http://${this.hostPort}`);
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
      return await fetch(`http://${this.hostPort}${path}`, init);
    } catch (e) {
      throw new AgentError(0, "network", `无法连接 Agent：${String(e)}`);
    }
  }

  private handleJob(job: Job): void {
    for (const l of [...this.listeners]) l(job);
    if (!isTerminal(job)) return;
    const p = this.pending.get(job.id);
    if (!p) return;
    this.pending.delete(job.id);
    if (this.pending.size === 0) this.stopPolling();
    if (job.status === "failed") p.reject(new PrintFailedError(job));
    else p.resolve(job);
  }

  private async refresh(id: string): Promise<void> {
    if (!this.pending.has(id)) return;
    try {
      const res = await this.request("GET", `/v1/jobs/${encodeURIComponent(id)}`);
      this.handleJob((await res.json()) as Job);
    } catch (e) {
      // 轮询期间的暂时性错误忽略，下个周期重试；404 说明任务不存在，直接失败。
      if (e instanceof AgentError && e.status === 404) {
        const p = this.pending.get(id);
        this.pending.delete(id);
        p?.reject(e);
      }
    }
  }

  private ensureSocket(): Promise<void> {
    if (this.socketReady) return this.socketReady;
    this.socketReady = new Promise<void>((resolve) => {
      let ws: WebSocket;
      try {
        ws = new WebSocket(`ws://${this.hostPort}/v1/ws?token=${this.token}`);
      } catch {
        this.fallBackToPolling();
        resolve();
        return;
      }
      this.socket = ws;
      this.socketState = "connecting";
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
        if (this.closed || this.socketState === "failed") return;
        this.fallBackToPolling();
        resolve();
      };
      ws.onerror = lost;
      ws.onclose = lost;
    });
    return this.socketReady;
  }

  private fallBackToPolling(): void {
    this.socketState = "failed";
    this.socket = undefined;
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
