// 与 crates/prt-core/src/template.rs 及本地服务的 JSON 形状一一对应。
// 长度单位 mm，字号单位 pt。带 serde 默认值的字段在这里是可选的。

export type Orientation = "portrait" | "landscape";
export type Align = "left" | "center" | "right";
export type BarcodeFormat = "qrcode" | "code128" | "ean13";

export interface Page {
  width: number;
  height: number;
  /** 默认 "portrait" */
  orientation?: Orientation;
}

export interface TextItem {
  type: "text";
  x: number;
  y: number;
  width: number;
  height: number;
  text: string;
  fontFamily?: string;
  /** 默认 10 */
  fontSize?: number;
  bold?: boolean;
  /** 默认 "left" */
  align?: Align;
  /** 默认 "#000000" */
  color?: string;
}

export interface ImageItem {
  type: "image";
  x: number;
  y: number;
  width: number;
  height: number;
  /** data URL；网址请先用 toDataUrl 转换 */
  src: string;
}

export interface BarcodeItem {
  type: "barcode";
  x: number;
  y: number;
  width: number;
  height: number;
  format: BarcodeFormat;
  value: string;
}

export interface LineItem {
  type: "line";
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  /** 默认 0.2 */
  strokeWidth?: number;
  /** 默认 "#000000" */
  color?: string;
}

export interface RectItem {
  type: "rect";
  x: number;
  y: number;
  width: number;
  height: number;
  /** 默认 0.2 */
  strokeWidth?: number;
  /** 默认 "#000000" */
  color?: string;
  fill?: string | null;
}

export type Item = TextItem | ImageItem | BarcodeItem | LineItem | RectItem;

export interface Template {
  version: number;
  page: Page;
  items: Item[];
}

export interface HtmlPage {
  width: number;
  height: number;
  /** 默认 "portrait" */
  orientation?: Orientation;
  /** 默认 10 */
  marginMm?: number;
}

export type Content =
  | { kind: "template"; template: Template }
  | { kind: "html"; html: string; page: HtmlPage };

export interface PrintOptions {
  printer?: string;
  copies?: number;
}

export interface Printer {
  name: string;
  isDefault: boolean;
}

export type JobStatus = "queued" | "rendering" | "printing" | "done" | "failed";

export interface Job {
  id: string;
  status: JobStatus;
  error?: string;
  /** 任务已完成，但有需要告诉用户的情况，例如打印机没有用请求的纸张（内容仍按 1:1 打印） */
  warning?: string;
}

export interface ConnectOptions {
  /** 默认 "127.0.0.1" */
  host?: string;
  /** 默认 [17521, 17522, 17523] */
  ports?: number[];
  /** 每个端口的探测超时（毫秒），默认 800 */
  timeoutMs?: number;
  /**
   * Agent 导入的 HTTPS 证书上的域名（该域名解析到 127.0.0.1），例如 "print.example.com"。
   * 只能是主机名，不带协议、端口和路径。设置后先按 securePorts 探测 HTTPS，都不通再退回 HTTP。
   */
  secureHost?: string;
  /** 默认 [17531, 17532, 17533] */
  securePorts?: number[];
}
