import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  AgentError,
  AgentNotFoundError,
  AuthorizationDeniedError,
  InvalidContentError,
  PrintFailedError,
  connect,
  type Content,
  type Job,
} from "../src/index";

const TOKEN = "a".repeat(64);
const content: Content = {
  kind: "template",
  template: { version: 1, page: { width: 100, height: 60 }, items: [] },
};

type Handler = (url: URL, init: RequestInit) => Response | Promise<Response>;

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

/** 把 fetch 替换成按 "METHOD host:port/path" 路由的假实现，并记录所有请求。 */
function stubFetch(routes: Record<string, Handler | Handler[]>) {
  const calls: { key: string; init: RequestInit }[] = [];
  const counters: Record<string, number> = {};
  const fn = vi.fn(async (input: RequestInfo | URL, init: RequestInit = {}) => {
    const url = new URL(String(input));
    const key = `${init.method ?? "GET"} ${url.host}${url.pathname}`;
    calls.push({ key, init });
    const entry = routes[key];
    if (!entry) throw new TypeError("fetch failed: connection refused");
    let handler: Handler;
    if (Array.isArray(entry)) {
      const i = counters[key] ?? 0;
      counters[key] = i + 1;
      handler = entry[Math.min(i, entry.length - 1)]!;
    } else {
      handler = entry;
    }
    return handler(url, init);
  });
  vi.stubGlobal("fetch", fn);
  return { calls, count: (key: string) => calls.filter((c) => c.key === key).length };
}

const ping = () => json({ name: "prt4web", version: "0.1.0" });
const auth = () => json({ token: TOKEN });
const okRoutes = {
  "GET 127.0.0.1:17521/v1/ping": ping,
  "POST 127.0.0.1:17521/v1/auth/request": auth,
};

class FakeWebSocket {
  static instances: FakeWebSocket[] = [];
  static autoError = false;
  static mode: "normal" | "throw" | "syncError" = "normal";
  readyState = 0;
  url: string;
  onopen: ((e: unknown) => void) | null = null;
  onmessage: ((e: { data: string }) => void) | null = null;
  onerror: ((e: unknown) => void) | null = null;
  onclose: ((e: unknown) => void) | null = null;
  closed = false;
  constructor(url: string) {
    this.url = url;
    if (FakeWebSocket.mode === "throw") throw new DOMException("mixed content", "SecurityError");
    FakeWebSocket.instances.push(this);
    if (FakeWebSocket.mode === "syncError") {
      this.readyState = 3;
      this.onerror?.({});
      this.onclose?.({});
      return;
    }
    setTimeout(() => {
      if (FakeWebSocket.autoError) {
        this.onerror?.({});
        this.onclose?.({});
      } else {
        this.onopen?.({});
      }
    }, 0);
  }
  close() {
    this.closed = true;
    this.onclose?.({});
  }
  push(job: Job) {
    this.onmessage?.({ data: JSON.stringify({ type: "job", job }) });
  }
}

const tick = (ms = 10) => new Promise((r) => setTimeout(r, ms));

beforeEach(() => {
  FakeWebSocket.instances = [];
  FakeWebSocket.autoError = false;
  FakeWebSocket.mode = "normal";
  vi.stubGlobal("WebSocket", FakeWebSocket);
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("connect", () => {
  it("探测到第二个端口上的 Agent", async () => {
    stubFetch({
      "GET 127.0.0.1:17522/v1/ping": () => json({ name: "prt4web", version: "9.9.9" }),
      "POST 127.0.0.1:17522/v1/auth/request": auth,
    });
    const client = await connect();
    expect(client.version).toBe("9.9.9");
  });

  it("忽略占用端口的其他程序", async () => {
    stubFetch({
      "GET 127.0.0.1:17521/v1/ping": () => json({ name: "nginx", version: "1" }),
      "GET 127.0.0.1:17522/v1/ping": ping,
      "POST 127.0.0.1:17522/v1/auth/request": auth,
    });
    const client = await connect();
    expect(client.version).toBe("0.1.0");
  });

  it("所有端口都没有 Agent 时抛 AgentNotFoundError，并带 downloadUrl", async () => {
    stubFetch({});
    const err = await connect().catch((e) => e);
    expect(err).toBeInstanceOf(AgentNotFoundError);
    expect(err.downloadUrl).toBe("https://github.com/if0rget/prt4web/releases");
  });

  it.each([403, 408])("用户拒绝时抛 AuthorizationDeniedError（%i）", async (status) => {
    stubFetch({
      "GET 127.0.0.1:17521/v1/ping": ping,
      "POST 127.0.0.1:17521/v1/auth/request": () => json({ error: "denied", message: "x" }, status),
    });
    await expect(connect()).rejects.toBeInstanceOf(AuthorizationDeniedError);
  });
});

describe("请求", () => {
  it("请求带 Authorization 头", async () => {
    const f = stubFetch({
      ...okRoutes,
      "GET 127.0.0.1:17521/v1/printers": () => json([{ name: "PDF", isDefault: true }]),
    });
    const client = await connect();
    const printers = await client.getPrinters();
    expect(printers).toEqual([{ name: "PDF", isDefault: true }]);
    const call = f.calls.find((c) => c.key === "GET 127.0.0.1:17521/v1/printers")!;
    expect(new Headers(call.init.headers).get("Authorization")).toBe(`Bearer ${TOKEN}`);
  });

  it("401 时重新授权并重试一次", async () => {
    const f = stubFetch({
      ...okRoutes,
      "GET 127.0.0.1:17521/v1/printers": [
        () => json({ error: "unauthorized", message: "x" }, 401),
        () => json([{ name: "PDF", isDefault: true }]),
      ],
    });
    const client = await connect();
    await expect(client.getPrinters()).resolves.toHaveLength(1);
    expect(f.count("POST 127.0.0.1:17521/v1/auth/request")).toBe(2);
    expect(f.count("GET 127.0.0.1:17521/v1/printers")).toBe(2);
  });

  it("连续两次 401 时抛 AgentError", async () => {
    stubFetch({
      ...okRoutes,
      "GET 127.0.0.1:17521/v1/printers": () => json({ error: "unauthorized", message: "x" }, 401),
    });
    const client = await connect();
    const err = await client.getPrinters().catch((e) => e);
    expect(err).toBeInstanceOf(AgentError);
    expect(err.status).toBe(401);
    expect(err.code).toBe("unauthorized");
  });

  it("preview 返回 PDF Blob", async () => {
    const f = stubFetch({
      ...okRoutes,
      "POST 127.0.0.1:17521/v1/preview": () =>
        new Response(new Uint8Array([0x25, 0x50, 0x44, 0x46]), {
          headers: { "content-type": "application/pdf" },
        }),
    });
    const client = await connect();
    const blob = await client.preview(content);
    expect(blob.type).toBe("application/pdf");
    expect(blob.size).toBe(4);
    const call = f.calls.find((c) => c.key === "POST 127.0.0.1:17521/v1/preview")!;
    expect(JSON.parse(call.init.body as string)).toEqual({ content });
  });

  it("422 映射成 InvalidContentError 并带 path", async () => {
    stubFetch({
      ...okRoutes,
      "POST 127.0.0.1:17521/v1/preview": () =>
        json({ error: "invalid_template", message: "宽度无效", path: "template.items[2].width" }, 422),
    });
    const client = await connect();
    const err = await client.preview(content).catch((e) => e);
    expect(err).toBeInstanceOf(InvalidContentError);
    expect(err.path).toBe("template.items[2].width");
    expect(err.message).toBe("宽度无效");
  });
});

describe("print", () => {
  const queued: Job = { id: "j1", status: "queued" };
  const jobRoutes = (extra: Record<string, Handler | Handler[]> = {}) => ({
    ...okRoutes,
    "POST 127.0.0.1:17521/v1/jobs": () => json(queued, 202),
    "GET 127.0.0.1:17521/v1/jobs/j1": () => json(queued),
    ...extra,
  });

  it("print 在收到 done 推送后 resolve", async () => {
    const f = stubFetch(jobRoutes());
    const client = await connect();
    const p = client.print(content, { copies: 2 });
    await tick();
    const ws = FakeWebSocket.instances[0]!;
    expect(ws.url).toBe(`ws://127.0.0.1:17521/v1/ws?token=${TOKEN}`);
    ws.push({ id: "other", status: "done" });
    ws.push({ id: "j1", status: "printing" });
    ws.push({ id: "j1", status: "done" });
    await expect(p).resolves.toEqual({ id: "j1", status: "done" });
    const post = f.calls.find((c) => c.key === "POST 127.0.0.1:17521/v1/jobs")!;
    expect(JSON.parse(post.init.body as string)).toEqual({ content, options: { copies: 2 } });
  });

  it("print 在收到 failed 推送后以 PrintFailedError reject，error.job.error 有内容", async () => {
    stubFetch(jobRoutes());
    const client = await connect();
    const p = client.print(content);
    const assertion = expect(p).rejects.toBeInstanceOf(PrintFailedError);
    await tick();
    FakeWebSocket.instances[0]!.push({ id: "j1", status: "failed", error: "缺纸" });
    await assertion;
    const err = await p.catch((e) => e);
    expect(err.job.error).toBe("缺纸");
  });

  it("POST 响应已是 done 时立即 resolve，不建立 WebSocket", async () => {
    stubFetch(jobRoutes({ "POST 127.0.0.1:17521/v1/jobs": () => json({ id: "j1", status: "done" }, 202) }));
    const client = await connect();
    await expect(client.print(content)).resolves.toMatchObject({ status: "done" });
    expect(FakeWebSocket.instances).toHaveLength(0);
  });

  it("订阅后补查一次任务状态，不漏掉中间到达的结果", async () => {
    stubFetch(jobRoutes({ "GET 127.0.0.1:17521/v1/jobs/j1": () => json({ id: "j1", status: "done" }) }));
    const client = await connect();
    await expect(client.print(content)).resolves.toMatchObject({ status: "done" });
  });

  it("WebSocket 连不上时改用轮询", async () => {
    FakeWebSocket.autoError = true;
    const f = stubFetch(
      jobRoutes({
        "GET 127.0.0.1:17521/v1/jobs/j1": [
          () => json({ id: "j1", status: "queued" }),
          () => json({ id: "j1", status: "printing" }),
          () => json({ id: "j1", status: "done" }),
        ],
      }),
    );
    const client = await connect();
    const job = await client.print(content);
    expect(job.status).toBe("done");
    expect(f.count("GET 127.0.0.1:17521/v1/jobs/j1")).toBeGreaterThanOrEqual(3);
  });

  it("close 后挂起的 print 以 AgentError(closed) reject", async () => {
    stubFetch(jobRoutes());
    const client = await connect();
    const p = client.print(content);
    const assertion = expect(p).rejects.toMatchObject({ status: 0, code: "closed" });
    await tick();
    client.close();
    await assertion;
    expect(FakeWebSocket.instances[0]!.closed).toBe(true);
  });
});

describe("on", () => {
  it("on('job') 的取消函数生效", async () => {
    stubFetch({
      ...okRoutes,
      "POST 127.0.0.1:17521/v1/jobs": () => json({ id: "j1", status: "queued" }, 202),
      "GET 127.0.0.1:17521/v1/jobs/j1": () => json({ id: "j1", status: "queued" }),
    });
    const client = await connect();
    const seen: Job[] = [];
    const off = client.on("job", (j) => seen.push(j));
    const p = client.print(content);
    p.catch(() => {});
    await tick();
    const ws = FakeWebSocket.instances[0]!;
    const before = seen.length; // 补查可能已推送过一次 queued
    ws.push({ id: "j1", status: "rendering" });
    expect(seen).toHaveLength(before + 1);
    off();
    ws.push({ id: "j1", status: "printing" });
    expect(seen).toHaveLength(before + 1);
    client.close();
  });
});

describe("生命周期与失败处理", () => {
  const fakeTimers = () =>
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval"] });
  const queuedJob = (id: string) => () => json({ id, status: "queued" }, 202);

  it("WebSocket 失败后再次 print() 会重连，连不上则继续轮询并结算", async () => {
    fakeTimers();
    FakeWebSocket.autoError = true;
    stubFetch({
      ...okRoutes,
      "POST 127.0.0.1:17521/v1/jobs": [queuedJob("j1"), queuedJob("j2")],
      "GET 127.0.0.1:17521/v1/jobs/j1": () => json({ id: "j1", status: "done" }),
      "GET 127.0.0.1:17521/v1/jobs/j2": [
        () => json({ id: "j2", status: "queued" }),
        () => json({ id: "j2", status: "done" }),
      ],
    });
    const client = await connect();
    const p1 = client.print(content);
    await vi.advanceTimersByTimeAsync(1000);
    await expect(p1).resolves.toMatchObject({ id: "j1" });
    const p2 = client.print(content);
    await vi.advanceTimersByTimeAsync(1000);
    await expect(p2).resolves.toMatchObject({ id: "j2", status: "done" });
    expect(FakeWebSocket.instances).toHaveLength(2);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("WebSocket 打开后掉线，下一次 print() 重新建立连接", async () => {
    stubFetch({
      ...okRoutes,
      "POST 127.0.0.1:17521/v1/jobs": [queuedJob("j1"), queuedJob("j2")],
      "GET 127.0.0.1:17521/v1/jobs/j1": () => json({ id: "j1", status: "queued" }),
      "GET 127.0.0.1:17521/v1/jobs/j2": () => json({ id: "j2", status: "queued" }),
    });
    const client = await connect();
    const p1 = client.print(content);
    await tick();
    FakeWebSocket.instances[0]!.push({ id: "j1", status: "done" });
    await p1;
    FakeWebSocket.instances[0]!.onclose?.({}); // 无挂起任务时掉线
    const p2 = client.print(content);
    await tick();
    expect(FakeWebSocket.instances).toHaveLength(2);
    FakeWebSocket.instances[1]!.push({ id: "j2", status: "done" });
    await expect(p2).resolves.toMatchObject({ id: "j2" });
  });

  it("POST 期间 close()：print 以 closed 拒绝，且不建立 WebSocket 或定时器", async () => {
    fakeTimers();
    let release!: () => void;
    const gate = new Promise<void>((r) => (release = r));
    stubFetch({
      ...okRoutes,
      "POST 127.0.0.1:17521/v1/jobs": async () => {
        await gate;
        return json({ id: "j1", status: "queued" }, 202);
      },
    });
    const client = await connect();
    const p = client.print(content);
    const assertion = expect(p).rejects.toMatchObject({ status: 0, code: "closed" });
    await vi.advanceTimersByTimeAsync(10);
    client.close();
    release();
    await assertion;
    expect(FakeWebSocket.instances).toHaveLength(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("轮询连续 5 次失败后以 network 错误拒绝并停止轮询", async () => {
    fakeTimers();
    FakeWebSocket.autoError = true;
    const f = stubFetch({
      ...okRoutes,
      "POST 127.0.0.1:17521/v1/jobs": queuedJob("j1"),
      "GET 127.0.0.1:17521/v1/jobs/j1": () => {
        throw new TypeError("connection refused");
      },
    });
    const client = await connect();
    const p = client.print(content);
    const assertion = expect(p).rejects.toMatchObject({ status: 0, code: "network" });
    await vi.advanceTimersByTimeAsync(5000);
    await assertion;
    expect(f.count("GET 127.0.0.1:17521/v1/jobs/j1")).toBe(5);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("轮询中 401 重试后仍 401 时立即拒绝", async () => {
    fakeTimers();
    FakeWebSocket.autoError = true;
    stubFetch({
      ...okRoutes,
      "POST 127.0.0.1:17521/v1/jobs": queuedJob("j1"),
      "GET 127.0.0.1:17521/v1/jobs/j1": () => json({ error: "unauthorized", message: "x" }, 401),
    });
    const client = await connect();
    const p = client.print(content);
    const assertion = expect(p).rejects.toMatchObject({ status: 401 });
    await vi.advanceTimersByTimeAsync(10);
    await assertion;
    expect(vi.getTimerCount()).toBe(0);
  });

  it("轮询中重新授权被拒绝时立即以 AuthorizationDeniedError 拒绝", async () => {
    fakeTimers();
    FakeWebSocket.autoError = true;
    stubFetch({
      ...okRoutes,
      "POST 127.0.0.1:17521/v1/auth/request": [auth, () => json({ error: "denied", message: "x" }, 403)],
      "POST 127.0.0.1:17521/v1/jobs": queuedJob("j1"),
      "GET 127.0.0.1:17521/v1/jobs/j1": () => json({ error: "unauthorized", message: "x" }, 401),
    });
    const client = await connect();
    const p = client.print(content);
    const assertion = expect(p).rejects.toBeInstanceOf(AuthorizationDeniedError);
    await vi.advanceTimersByTimeAsync(10);
    await assertion;
    expect(vi.getTimerCount()).toBe(0);
  });

  it("抛错的 on('job') 监听器不影响 print() 结算", async () => {
    stubFetch({
      ...okRoutes,
      "POST 127.0.0.1:17521/v1/jobs": queuedJob("j1"),
      "GET 127.0.0.1:17521/v1/jobs/j1": () => json({ id: "j1", status: "queued" }),
    });
    const client = await connect();
    client.on("job", () => {
      throw new Error("boom");
    });
    const p = client.print(content);
    await tick();
    FakeWebSocket.instances[0]!.push({ id: "j1", status: "done" });
    await expect(p).resolves.toMatchObject({ status: "done" });
  });

  it.each(["throw", "syncError"] as const)(
    "WebSocket 构造失败（%s）：首个 print 靠轮询结算，之后的 print 也能结算",
    async (mode) => {
      fakeTimers();
      FakeWebSocket.mode = mode;
      const f = stubFetch({
        ...okRoutes,
        "POST 127.0.0.1:17521/v1/jobs": [queuedJob("j1"), queuedJob("j2")],
        "GET 127.0.0.1:17521/v1/jobs/j1": [
          () => json({ id: "j1", status: "queued" }),
          () => json({ id: "j1", status: "done" }),
        ],
        "GET 127.0.0.1:17521/v1/jobs/j2": [
          () => json({ id: "j2", status: "queued" }),
          () => json({ id: "j2", status: "done" }),
        ],
      });
      const client = await connect();
      const p1 = client.print(content);
      await vi.advanceTimersByTimeAsync(1000);
      await expect(p1).resolves.toMatchObject({ id: "j1", status: "done" });
      expect(vi.getTimerCount()).toBe(0);
      const p2 = client.print(content);
      await vi.advanceTimersByTimeAsync(1000);
      await expect(p2).resolves.toMatchObject({ id: "j2", status: "done" });
      expect(vi.getTimerCount()).toBe(0);
      expect(f.count("GET 127.0.0.1:17521/v1/jobs/j2")).toBe(2);
    },
  );
});
