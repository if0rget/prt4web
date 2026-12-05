# 用 HTTPS 访问 prt4web

prt4web 默认在 `http://127.0.0.1:17521`（被占用时依次是 `17522`、`17523`）上提供本地打印服务。导入证书后，它还会在 `17531`、`17532`、`17533` 中第一个可用的端口上提供 HTTPS 和 WSS，接口与 HTTP 完全相同；HTTP 端口照常保留。两者都只监听 `127.0.0.1`。

## 什么时候需要证书

网页是 `https://` 打开的，而浏览器不允许它访问 `http://127.0.0.1` 时才需要。按浏览器的公开规范，`127.0.0.1` 被视为可信地址，HTTPS 网页可以直接访问；但部分浏览器、旧版本或企业策略会把这种请求当作“混合内容”拦截，或拦截 `ws://` 连接。**本项目还没有实测过各浏览器的实际表现**（[浏览器连通性验证](findings/browser-connectivity.md)里的浏览器矩阵还是空的），以上是按规范的预期。遇到这种情况，就需要让网页改用 `https://<你的域名>:<端口>` 访问 Agent。

网页本身是 `http://` 的，或者 HTTP 方式已经能连上，就不需要证书。

## 准备证书

1. 选一个你自己控制的域名，例如 `print.example.com`。
2. 在 DNS 里给它加一条 A 记录，指向 `127.0.0.1`。这样每台电脑上的浏览器访问这个域名时，连的都是本机的 Agent。
3. 用 **DNS 验证**方式申请证书（例如 Let's Encrypt 的 DNS-01 验证，`certbot`、`acme.sh`、`lego` 都支持）。域名指向 `127.0.0.1`，证书机构无法通过 HTTP 访问它，所以只能用 DNS 验证。
4. 得到两个 PEM 文件：
   - 证书文件：以 `-----BEGIN CERTIFICATE-----` 开头，可以包含中间证书（例如 `fullchain.pem`）。**建议导入含中间证书的完整链**，否则部分浏览器可能不信任。
   - 私钥文件：以 `-----BEGIN PRIVATE KEY-----`、`-----BEGIN RSA PRIVATE KEY-----` 或 `-----BEGIN EC PRIVATE KEY-----` 开头（例如 `privkey.pem`）。私钥不能设置密码；设置了密码的私钥可以用 `openssl pkey -in 原文件 -out 新文件` 去掉密码后再导入。

证书里必须有 DNS 名称（SAN）。支持通配证书：`*.example.com` 能用于 `print.example.com`，但不能用于 `example.com` 或 `a.b.example.com`。

### 每个部署使用自己的证书

一张证书对应一把私钥，而这把私钥必须放在每台运行 Agent 的电脑上。如果软件厂商把同一张证书和私钥分发给所有客户，任何一台电脑上的人都能取出私钥，冒充这个域名做中间人攻击，证书机构发现后也会吊销这张证书，导致所有客户同时无法使用。因此请每个部署（每家企业或每个内部系统）用自己的域名、自己申请证书，不要分发共用的私钥。

## 导入证书

1. 打开 prt4web 的设置窗口（点托盘图标，或再次启动程序）。
2. 在“HTTPS 证书”一节点 `导入证书`，依次选择证书文件和私钥文件。
3. 导入成功后，设置页显示证书上的域名、到期时间和 HTTPS 端口。不需要重启程序。

导入时会检查：两个文件都是 PEM 格式且不超过 1 MiB、私钥没有设置密码、私钥与证书匹配、证书里有域名、证书没有过期。检查不通过时给出原因，原有的证书不受影响。

证书和私钥保存在配置目录的 `tls/` 下（Linux 上是 `~/.config/io.github.if0rget.prt4web/tls/`），目录权限为 `0700`，文件权限为 `0600`。私钥不会通过任何接口返回，也不会写进日志。

- **更换证书**：证书快到期时，直接再导入新的证书和私钥，会替换旧的一对。
- **证书过期**：运行中的 HTTPS 服务不会停止，但浏览器会拒绝连接；设置页会用红字标出“证书已过期”。请尽快导入新证书。
- **移除证书**：点 `移除`，HTTPS 端口立即停止接受新连接，证书和私钥文件被删除；已经建立的 WSS 连接不会被断开，直到网页自己断开（例如刷新页面）。HTTP 服务不受影响。
- 启动时证书文件损坏，或 `17531`～`17533` 都被占用，HTTPS 不启动（设置页的 HTTPS 端口显示“未能启动”），HTTP 照常工作。

### Windows 上的证书文件

证书和私钥保存在 Agent 的配置目录下的 `tls` 子目录：默认是 `%APPDATA%\io.github.if0rget.prt4web\tls\`（即 `C:\Users\<用户名>\AppData\Roaming\...`）。Windows 上 Agent 不额外设置文件权限（unix 上是目录 0700、文件 0600），访问控制完全继承自上级目录。

在一台 Windows 11 开发机上用 `icacls` 查看上级目录 `%APPDATA%`（Agent 尚未在这台机器上创建过自己的目录，所以查看的是将来会被继承的那一层）：

```
C:\Users\<用户名>\AppData\Roaming NT AUTHORITY\SYSTEM:(I)(OI)(CI)(F)
                               BUILTIN\Administrators:(I)(OI)(CI)(F)
                               <主机名>\<用户名>:(I)(OI)(CI)(F)
```

也就是只有当前用户、SYSTEM 和管理员组有完全控制权（`(I)` 表示继承，`(OI)(CI)` 表示子文件和子目录继续继承），其他普通用户读不到。`%LOCALAPPDATA%\Temp` 的 ACL 相同。注意：

- 设置了环境变量 `PRT4WEB_HOME` 时，配置目录改为 `<PRT4WEB_HOME>\config`，ACL 取决于那个位置，不一定同样严格。
- 管理员和 SYSTEM 能读到私钥，这与 Windows 上其他应用的用户级数据一致；不要把证书目录放在所有用户可读的位置（例如 `C:\Users\Public`）。
- 导入新证书时的“替换已有文件”用重命名完成，Windows 上的单元测试（`tls_store`，10 项）全部通过，包括覆盖已有证书一对的场景。

## 检查是否生效

```bash
curl -s https://print.example.com:17531/v1/ping
# {"name":"prt4web","version":"0.1.0"}
```

使用自签证书测试时，加上 `--cacert cert.pem`；域名还没有 DNS 记录时，加上 `--resolve print.example.com:17531:127.0.0.1`。

HTTPS 端口只接受发往 `127.0.0.1`、`localhost` 和证书上域名的请求（`Host` 头），端口也必须一致；其他主机名一律返回 403，防止 DNS 重绑定。主机名不区分大小写，但末尾带点的写法（`print.example.com.`）不被接受。

## SDK 配置

```js
import { connect } from "@prt4web/sdk";

const client = await connect({
  secureHost: "print.example.com", // 证书上的域名，只写主机名，不带 https:// 和端口
  // securePorts: [17531, 17532, 17533], // 默认值
});
```

设置了 `secureHost` 时，SDK 先依次探测 `https://print.example.com:17531/v1/ping`、`17532`、`17533`，都不通再退回 `http://127.0.0.1:17521` 等 HTTP 端口。连上 HTTPS 后，之后的所有请求都走 HTTPS，任务状态推送也改用 `wss://`。`secureHost` 带了协议、端口、路径或空白时，`connect()` 抛出 `TypeError`。

不设置 `secureHost` 时，SDK 的行为与之前完全一样，只访问 HTTP。

HTTP 和 HTTPS 共用同一份授权：在其中一个端口上授权过的网站，令牌在另一个端口上同样有效。
