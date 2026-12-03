import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { connect, type Content } from "../src/index";

const TOKEN = "b".repeat(64);
const content: Content = {
  kind: "template",
  template: { version: 1, page: { width: 100, height: 60 }, items: [] },
};

type Handler = () => Response;

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

/** 按 "METHOD scheme://host:port/path" 路由的假 fetch，记录所有请求的完整地址。 */
function stubFetch(routes: Record<string, Handler>) {
  const urls: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init: RequestInit = {}) => {
      const url = new URL(String(input));
      urls.push(url.href);
      const handler = routes[`${init.method ?? "GET"} ${url.origin}${url.pathname}`];
      if (!handler) throw new TypeError("fetch failed: connection refused");
      return handler();
    }),
  );
  return urls;
}

const ping = () => json({ name: "prt4web", version: "0.1.0" });
const auth = () => json({ token: TOKEN });
const job = () => json({ id: "j1", status: "queued" }, 202);

class FakeWebSocket {
  static urls: string[] = [];
  readyState = 0;
  onopen: ((e: unknown) => void) | null = null;
  onmessage: ((e: { data: string }) => void) | null = null;
  onerror: ((e: unknown) => void) | null = null;
  onclose: ((e: unknown) => void) | null = null;
  constructor(url: string) {
    FakeWebSocket.urls.push(url);
  }
  close() {}
}

beforeEach(() => {
  FakeWebSocket.urls = [];
  vi.stubGlobal("WebSocket", FakeWebSocket);
});
afterEach(() => {
  vi.unstubAllGlobals();
});

describe("secureHost", () => {
  it("设置 secureHost 时优先连 HTTPS", async () => {
    const urls = stubFetch({
      "GET https://print.example.com:17531/v1/ping": ping,
      "POST https://print.example.com:17531/v1/auth/request": auth,
      "GET http://127.0.0.1:17521/v1/ping": ping,
      "POST http://127.0.0.1:17521/v1/auth/request": auth,
      "GET https://print.example.com:17531/v1/printers": () => json([]),
    });
    const client = await connect({ secureHost: "print.example.com" });
    expect(urls[0]).toBe("https://print.example.com:17531/v1/ping");
    expect(urls[1]).toBe("https://print.example.com:17531/v1/auth/request");
    await client.getPrinters();
    expect(urls[2]).toBe("https://print.example.com:17531/v1/printers");
    expect(urls.some((u) => u.startsWith("http:"))).toBe(false);
    client.close();
  });

  it("按 securePorts 依次探测", async () => {
    const urls = stubFetch({
      "GET https://print.example.com:20002/v1/ping": ping,
      "POST https://print.example.com:20002/v1/auth/request": auth,
    });
    const client = await connect({ secureHost: "print.example.com", securePorts: [20001, 20002] });
    expect(urls.slice(0, 2)).toEqual([
      "https://print.example.com:20001/v1/ping",
      "https://print.example.com:20002/v1/ping",
    ]);
    client.close();
  });

  it("HTTPS 都不通时退回 HTTP", async () => {
    const urls = stubFetch({
      "GET http://127.0.0.1:17521/v1/ping": ping,
      "POST http://127.0.0.1:17521/v1/auth/request": auth,
    });
    const client = await connect({ secureHost: "print.example.com" });
    expect(urls.slice(0, 4)).toEqual([
      "https://print.example.com:17531/v1/ping",
      "https://print.example.com:17532/v1/ping",
      "https://print.example.com:17533/v1/ping",
      "http://127.0.0.1:17521/v1/ping",
    ]);
    expect(urls[4]).toBe("http://127.0.0.1:17521/v1/auth/request");
    client.close();
  });

  it("连上 HTTPS 后 WebSocket 用 wss", async () => {
    stubFetch({
      "GET https://print.example.com:17531/v1/ping": ping,
      "POST https://print.example.com:17531/v1/auth/request": auth,
      "POST https://print.example.com:17531/v1/jobs": job,
      "GET https://print.example.com:17531/v1/jobs/j1": job,
    });
    const client = await connect({ secureHost: "print.example.com" });
    void client.print(content).catch(() => {});
    await new Promise((r) => setTimeout(r, 10));
    expect(FakeWebSocket.urls).toHaveLength(1);
    expect(FakeWebSocket.urls[0]!.startsWith("wss://print.example.com:17531/v1/ws")).toBe(true);
    client.close();
  });

  it("没设置 secureHost 时不发任何 https 请求", async () => {
    const urls = stubFetch({
      "GET http://127.0.0.1:17521/v1/ping": ping,
      "POST http://127.0.0.1:17521/v1/auth/request": auth,
      "POST http://127.0.0.1:17521/v1/jobs": job,
      "GET http://127.0.0.1:17521/v1/jobs/j1": job,
    });
    const client = await connect({ securePorts: [17531] });
    void client.print(content).catch(() => {});
    await new Promise((r) => setTimeout(r, 10));
    expect(urls.length).toBeGreaterThan(0);
    expect(urls.every((u) => u.startsWith("http://127.0.0.1:17521/"))).toBe(true);
    expect(FakeWebSocket.urls[0]!.startsWith("ws://127.0.0.1:17521/v1/ws")).toBe(true);
    client.close();
  });

  it.each([
    "https://print.example.com",
    "print.example.com:17531",
    "print.example.com/v1",
    "print example.com",
    " print.example.com",
    "",
    "print.example.com?x=1",
    "user@print.example.com",
  ])("secureHost 不是纯主机名时抛出 TypeError：%j", async (secureHost) => {
    const urls = stubFetch({});
    await expect(connect({ secureHost })).rejects.toBeInstanceOf(TypeError);
    expect(urls).toHaveLength(0);
  });
});
