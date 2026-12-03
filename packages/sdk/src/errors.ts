import type { Job } from "./types";

export const DOWNLOAD_URL = "https://github.com/if0rget/prt4web/releases";

/** 所有端口都探测不到 Agent。 */
export class AgentNotFoundError extends Error {
  downloadUrl = DOWNLOAD_URL;
  constructor(message = "未检测到 prt4web Agent，请先下载并运行") {
    super(message);
    this.name = "AgentNotFoundError";
  }
}

/** 用户拒绝授权，或超时未答复。 */
export class AuthorizationDeniedError extends Error {
  constructor(message = "用户拒绝了授权请求") {
    super(message);
    this.name = "AuthorizationDeniedError";
  }
}

/** 服务端 422：打印内容无效。 */
export class InvalidContentError extends Error {
  path?: string;
  constructor(message: string, path?: string) {
    super(message);
    this.name = "InvalidContentError";
    this.path = path;
  }
}

/** 打印任务到达 failed。 */
export class PrintFailedError extends Error {
  job: Job;
  constructor(job: Job) {
    super(job.error ?? "打印失败");
    this.name = "PrintFailedError";
    this.job = job;
  }
}

/** 其他非 2xx 响应；网络错误为 status 0、code "network"；客户端关闭为 status 0、code "closed"。 */
export class AgentError extends Error {
  status: number;
  code: string;
  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = "AgentError";
    this.status = status;
    this.code = code;
  }
}
