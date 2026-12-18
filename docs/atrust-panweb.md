# vpn.buaa.edu.cn (Sangfor aTrust) PANWEB 接入说明

本文档记录 2026-12-18 逆向与真实账号实测得出的 `vpn.buaa.edu.cn` 接入路径；已在 autoBUAA 中实现（`backend/src/buaa/atrust.rs`、`webvpn.rs`）。
所有结论均经过实测验证；不包含任何账号、票据或 cookie 值。

## 0. 结论摘要

- `vpn.buaa.edu.cn` 是 Sangfor aTrust 2.x。**不要**走 zju-connect 裸隧道：博雅/阳光打卡/uc 在 aTrust 里是 PANWEB-only 资源，L3 CONNECT 返回 500，裸隧道不完整。
- 可行路径是 aTrust 的 **PANWEB/ALLWEB 服务端 URL 重写代理**：`https://<改写域名>.vpn.buaa.edu.cn:8118`。它是纯 HTTP/cookie 模型，可以像 wengine 一样在进程内集成，不需要外部进程、TUN 或本地代理端口。
- 实测全部核心目标打通：SSO、uc/app、博雅 token 链、阳光打卡 OAuth 到 uid/token、iclass 8346/8347/8081、健康云 `10.212.28.38` 完整登录。
- TLS 证书合法有效，**不需要**跳过证书校验。
- 集成成本集中在三块：URL 双向改写、aTrust 载体会话登录、两层 SSO 的会话编排。

## 1. 概念模型：两层会话

实现前必须理解 aTrust 模式下存在**两层互相独立的认证**：

```text
┌─────────────────────────────────────────────────────────────┐
│ 第 1 层：aTrust 载体会话 (vpn.buaa.edu.cn 主站, sid cookies)    │
│   用【直接 SSO】的 CAS ticket 换取。决定“能不能用 PANWEB 代理”。 │
├─────────────────────────────────────────────────────────────┤
│ 第 2 层：业务 SSO 会话 (mapped SSO 子域上的 CASTGC)             │
│   在 PANWEB 内部重新登录一次 CAS。决定“能不能进博雅/健康云等”。  │
└─────────────────────────────────────────────────────────────┘
```

- 第 1 层的 CAS 走 **直连** `sso.buaa.edu.cn`（aTrust 门户本身是公网入口，CAS 跳转也指向公网 SSO）。
- 第 2 层的 CAS 走 **PANWEB 映射后的** `sso-buaa-edu-cn-s.vpn.buaa.edu.cn:8118`，cookie 作用域是该子域，与第 1 层的 CASTGC 不通用。
- 因此首次部署时用户最多可能遇到**两次**验证码（两层各一次）。两层都复用现有 `captcha.rs` 离线识别即可。第 1 层成功后会建立直接 SSO 的 CASTGC，之后载体续期可以静默取票据，不再需要密码/验证码。

## 2. PANWEB URL 重写规则

### 2.1 常量（来自 aTrust `clientResource` 的 `panConf`）

```json
{ "scheme": "https", "domain": "vpn.buaa.edu.cn", "port": "8118", "enable": true }
```

合成形式（出自门户前端 `app.*.js`）：

```text
{scheme}://{rewriteAddress}.{domain}:{port}{pathname}{query}{hash}
```

### 2.2 rewriteAddress 算法（精确）

输入：原始 URL 的 `hostname`（小写）与显式 `port`。

1. 把 hostname 中的 `-` 全部替换为 `--`（先做这个，保证可逆）。
2. 把 `.` 替换为 `-`；把 `:` 替换为 `-`（冒号只与 IPv6 有关）。
3. 如果 URL 里**显式写了非默认端口**（http≠80、https≠443；不写端口或写默认端口都不算），追加 `-{port}-p`。
4. 如果 scheme 是 `https`，追加 `-s`。
5. IPv6 另有 `-v6`/`-v46` 后缀规则，autoBUAA 用不到，且实测 IPv4 加 `-v46` 会 502 —— **IPv4 不要加任何后缀**。

### 2.3 实测示例（均已验证）

| 原始 URL | PANWEB URL |
|---|---|
| `https://sso.buaa.edu.cn/login` | `https://sso-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/login` |
| `https://bykc.buaa.edu.cn/sscv/cas/login` | `https://bykc-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/sscv/cas/login` |
| `https://ygdk.buaa.edu.cn/` | `https://ygdk-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/` |
| `https://app.buaa.edu.cn/uc/api/oauth/index?...` | `https://app-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/uc/api/oauth/index?...` |
| `https://qywx.buaa.edu.cn/` | `https://qywx-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/` |
| `https://iclass.buaa.edu.cn:8346/?type=jumpMyCenter` | `https://iclass-buaa-edu-cn-8346-p-s.vpn.buaa.edu.cn:8118/?type=jumpMyCenter` |
| `https://iclass.buaa.edu.cn:8347/app/user/login.action` | `https://iclass-buaa-edu-cn-8347-p-s.vpn.buaa.edu.cn:8118/app/user/login.action` |
| `http://iclass.buaa.edu.cn:8081/app/common/get_timestamp.action` | `https://iclass-buaa-edu-cn-8081-p.vpn.buaa.edu.cn:8118/app/common/get_timestamp.action` |
| `http://10.212.28.38/index.php` | `https://10-212-28-38.vpn.buaa.edu.cn:8118/index.php` |

注意：无论上游是 http 还是 https，PANWEB 对外**始终是 https + 8118**。query 和 fragment 原样保留。

### 2.4 逆变换（必须实现，且必须无损）

逆向步骤：

1. host 必须以 `.vpn.buaa.edu.cn` 结尾且端口为 8118；取最左一个 label 作为编码串（改写后不含 `.`，所以一定只有一个 label）。主站 `vpn.buaa.edu.cn` 本身不是上游 URL，原样返回。
2. 结尾是 `-s` → scheme 为 https 并去掉该后缀；否则为 http。
3. 此时结尾若匹配 `-(\d+)-p` → 提取显式端口并去掉。
4. 扫描剩余字符串解码：`--` → 字面 `-`，单个 `-` → `.`。
5. 重新拼接 `scheme://host[:port]{path}{query}{fragment}`。

**为什么必须无损**：`boya.rs` 的 `token_from_url`、`classroom.rs` 的 `host_port` / `is_allowed_login_hop`、`ygdk.rs` 的 `code_from_url` 都是先 `from_webvpn_url` 还原再校验 host/port 的。逆变换错一点，redirect 链校验就会拒绝。

Rust 伪代码：

```rust
fn atrust_encode_host(host: &str) -> String {
    host.replace('-', "--").replace('.', "-").replace(':', "-")
}

fn to_atrust_url(url: &str) -> String {
    let u = Url::parse(url).unwrap();
    let host = u.host_str().unwrap().to_lowercase();
    let mut enc = atrust_encode_host(&host);
    if let Some(port) = u.port() {           // Url::port() 仅在非默认显式端口时为 Some
        enc += &format!("-{port}-p");
    }
    if u.scheme() == "https" {
        enc += "-s";
    }
    format!("https://{enc}.vpn.buaa.edu.cn:8118{}{}", u.path(), suffix(&u))
}

fn atrust_decode_host(enc: &str) -> String {
    // '--' -> '-', '-' -> '.'，一次扫描完成
    let mut out = String::new();
    let mut chars = enc.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '-' {
            if chars.peek() == Some(&'-') {
                chars.next();
                out.push('-');
            } else {
                out.push('.');
            }
        } else {
            out.push(c);
        }
    }
    out
}
```

`url::Url::port()` 的语义（默认端口返回 `None`）恰好与 PANWEB 的“非默认显式端口”规则一致，可直接利用。

## 3. aTrust 载体会话登录流程（精确规格）

以下顺序在 2026-12-18 用真实账号完整验证。任何一步的形状不对都会失败，请严格按此实现。

### 3.1 常量

```text
USER_AGENT = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) aTrustTray/2.4.10.50 Chrome/83.0.4103.94 Electron/9.0.2 Safari/537.36 aTrustTray-Linux-Plat-Ubuntu-x64 SPCClientType"
x-sdp-rid     = base64("vpn.buaa.edu.cn")        # 即 dnBuLmJ1YWEuZWR1LmNu
x-sdp-traceid = 随机 8 位小写 hex（每次请求新生成）
```

建议整层载体会话都使用这个 UA（与 zju-connect 一致）；autoBUAA 业务层的普通浏览器 UA 只在 mapped 业务请求上使用亦可，但载体会话接口务必用这个。

### 3.2 第 1 步：获取 CAS service ticket（直接 SSO，不消费）

对直接 SSO 发起 CAS 登录，service 固定为：

```text
https://vpn.buaa.edu.cn:443/passport/v1/auth/cas?sfDomain=cas74102
```

即登录入口：

```text
GET https://sso.buaa.edu.cn/login?service=https%3A%2F%2Fvpn.buaa.edu.cn%3A443%2Fpassport%2Fv1%2Fauth%2Fcas%3FsfDomain%3Dcas74102
```

- 若已有 CASTGC：直接 302 回 `https://vpn.buaa.edu.cn:443/passport/v1/auth/cas?sfDomain=cas74102&ticket=ST-...`。**不要跟随这个跳转**，从 Location 里取出 ticket（ticket 只能消费一次）。
- 若没有 CASTGC：走现有 CAS 表单登录流程（含 `captcha.rs` 离线识别），提交后同样在跳转链中**截获**带 ticket 的 Location，不要消费。
- 这个直接 SSO 的 cookie jar 建议持久化（见 §6），后续载体续期可静默重复本步。

### 3.3 第 2 步：初始化 aTrust 会话

```text
GET https://vpn.buaa.edu.cn/passport/v1/public/authConfig?clientType=SDPClient&platform=Linux&lang=en-US&needTicket=1
Headers: User-Agent(上述), x-sdp-rid, x-sdp-traceid
```

- 响应 `data.security.csrfToken`（36 字符），后续请求放 `x-csrf-token`。
- 响应同时 Set-Cookie：`sid` / `sid.sig` / `sid-legacy` / `sid-legacy.sig` / `straceid` / `straceid.sig` / `lang`（此时是**未登录**会话，`data.isLogin == 0`）。
- 响应里还有 `antiMITMAttackData`（`enable: 0`）。**不需要**实现 zju-connect 的 anti-MITM/HMAC 签名——浏览器形态登录用不到，已实测。

### 3.4 第 3 步：消费 CAS ticket（最大的坑在这里）

**重新构造** canonical callback，不要照抄 CAS 返回的 Location：

```text
GET https://vpn.buaa.edu.cn/passport/v1/auth/cas?sfDomain=cas74102&ticket={ticket}
Headers: User-Agent(上述), x-csrf-token, x-sdp-traceid
```

关键约束（每一条都实测过反例）：

- **不要**带显式 `:443`（CAS Location 里有 `:443`，照抄会返回 `err_info` 错误页）；
- **不要**在这一步拼接 `clientType/platform/lang`（拼接后实测 401）；
- 不要跟随 302，自己读 Location。

成功时响应为 302 到：

```text
/portal/shortcut.html?source=auth_cas&dest=...&data=<urlencoded JSON>&...
```

`data` 解码后是 JSON：

```json
{ "env": { "need": true, "timing": ... }, "ticket": "<portal ticket>" }
```

失败时 Location 里没有 `data`，只有 `err_info/type/source/dest`。`data.env.need` 为 true 时必须继续第 4 步。

### 3.5 第 4 步：reportEnv（浏览器形态，简单 payload）

> 2026-12-18 真实账号复核：在 `auth/cas` 之后、`authCheck` 之前必须调用一次
> `GET /passport/v1/public/authConfig?clientType=SDPClient&platform=Linux&lang=en-US&mod=1`
> （浏览器 shortcut 页在 `reportEnv` 前调用；放在 `reportEnv` 前后均可）。缺少这一步时
> `authCheck` 返回 `code=75510008, message="Failed", data.nextService="auth/authCheck"`。

```text
POST https://vpn.buaa.edu.cn/controller/v1/public/reportEnv?clientType=SDPClient&platform=Linux&lang=en-US
Headers: Content-Type: application/json, x-csrf-token, x-sdp-traceid
```

```json
{
  "ticket": "<上一步 data.ticket>",
  "deviceId": "<32 位随机 hex>",
  "env": { "endpoint": { "device_id": "<同一个 deviceId>", "device": { "type": "browser" } } }
}
```

- 实测返回 `code: 0` 即成功。**不需要** mac 地址、不需要 X-Request-Sig。
- deviceId 应当在会话生命周期内保持稳定（可存入 session state），不要每次随机。

### 3.6 第 5 步：authCheck（不可省略）

```text
GET https://vpn.buaa.edu.cn/passport/v1/auth/authCheck?clientType=SDPClient&platform=Linux&lang=en-US
Headers: x-csrf-token, x-sdp-traceid
```

- 成功返回 `code: 0`，`data` 含 `userName/displayName/sidTicket/nextService` 等。
- 实测：reportEnv 之后、authCheck 之前 `authConfig` 仍是 `isLogin=0`，PANWEB 仍被弹回 portal shortcut；authCheck 之后才变为 `isLogin=1`。**这一步是会话生效的分界线。**
- 若 `data.nextService` 非空（例如要求二次认证），目前可以直接视为登录失败并提示；实测该账号没有触发。

### 3.7 会话有效性检查 / 续期

```text
GET /passport/v1/public/authConfig?clientType=SDPClient&platform=Linux&lang=en-US&mod=1
```

- `data.isLogin == 1` → 载体会话有效；
- 否则按 §3.2–3.6 重新登录（有 CASTGC 时 §3.2 静默）。
- 会话短时复用已验证（数十分钟级）；确切 TTL 未测量，按“可能随时失效”设计，遇到 auth wall 就重登。

## 4. PANWEB verify 握手与 cookie 模型

载体会话建立后，第一次访问**每个** mapped 子域时的固定流程：

```text
GET https://sso-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/login
  -> 302 https://vpn.buaa.edu.cn:443/controller/v1/public/verify?t=<jwt>
  -> 302 https://sso-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/login?sdpAppCode=...&unitId=...
  -> 302 https://sso-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/login   (Set-Cookie: sdp_user_token, Domain=.vpn.buaa.edu.cn)
  -> 200 真实上游页面                                          (Set-Cookie: _zte_sid_, host-only)
```

- 2026-12-18 复核：verify 后会先回到带 `sdpAppCode`/`unitId` 的 mapped URL，再 302 到清理后的同路径 URL；`_zte_sid_` 是在清理后的 URL 响应上种下的。手动跟随跳转时需要把这一步也走完，否则下一次请求仍会触发 verify 或拿到 302。
- verify 成功后会在**该 mapped 子域**上种 host-only cookie `_zte_sid_`；每个子域独立。
- 整个握手就是普通的 302 链：reqwest 开自动跳转 + 正确实现 host-only cookie 的 jar 即可透明通过。现有 `Jar` 已正确处理 host-only 与 domain cookie，无需改动。
- verify 的 JWT 里嵌入了浏览器/环境信息和 return URL，**服务端自校验，客户端不需要构造或修改它**，只管跟随跳转。
- 如果载体会话无效，verify 会落到 `/portal/shortcut.html`（约 5.8 KB 的 loading 页）而不是回目标站——这就是 auth wall，见 §5.3。

其他注意事项：

- PANWEB 会在 HTML 里注入 `<script src=/sf-webproxy/api/vpn-config></script>` 等标记，属正常现象；JSON API 不受影响。
- 上游发的 redirect Location 已被 PANWEB 改写成 mapped 形式，跟随前**不需要**也不能再二次改写。当前各模块在手动跟随跳转时调用 `route_url(from_webvpn_url(next), net)` 的模式天然兼容：from 还原、to 重写后是同一个 URL。
- mapped 业务站点的 cookie 均为 host-only（如 mapped SSO 的 `CASTGC`、健康云的 `PHPSESSID/userKey`），现有 Jar 语义正确。

## 5. autoBUAA 集成点

### 5.1 `Net` 枚举与状态键（`backend/src/buaa/mod.rs`）

- 新增 `Net::AtrustPanweb`（serde snake_case → `atrust_panweb`）。
- `http()`/`save_cookies` 以 `net.as_str()` 为键持久化 cookie，自动生效。
- 网络设置 API/前端枚举需要同步加选项（`api/mod.rs`、前端 `SettingsView`/`client.ts`）。

### 5.2 URL 改写（`backend/src/buaa/webvpn.rs`）

- 现文件是 wengine 专用。建议：
  - 保留 wengine 逻辑；
  - 新增 `atrust` 子模块或同级函数实现 §2 的正/逆变换；
  - `route_url` / `from_webvpn_url` 改为按 `Net` 分派；
  - `is_vpn_gateway_url` 扩展识别 aTrust portal（见下）。
- 单元测试直接用 §2.3 的表格做正/逆 roundtrip。

### 5.3 认证墙识别（`mod.rs` 的 `is_auth_wall` / `webvpn.rs` 的 `is_vpn_gateway_url`）

aTrust 的 auth wall 特征：

- URL host 是 `vpn.buaa.edu.cn` 且 path 以 `/portal/shortcut.html` 或 `/controller/v1/public/verify` 开头；
- 或最终页面是 shortcut loading（小体积、含 `shortcut` 字样、无业务标记）。

注意 mapped 子域不算 gateway。`classroom.rs` 的 `final_url_is_auth` 里写死了 `d.buaa.edu.cn`，需要泛化。

### 5.4 载体会话管理（新模块，建议 `backend/src/buaa/atrust.rs`）

职责：

1. 按 §3 完成登录/续期，持有 csrfToken、deviceId；
2. 与业务 cookie **共用同一个 Jar**（verify 需要在访问 mapped 子域时带上主站 `sid`；主站 cookie 是 `vpn.buaa.edu.cn` host/domain cookie， mapped 子域请求会命中 `*.vpn.buaa.edu.cn` 的 domain 匹配——这一点现有 Jar 已正确）；
3. 在 `sso::login` 之前确保载体会话有效：任何模块调 `sso::login(app, Net::AtrustPanweb, ..)` 或直接发业务请求前，先 `atrust::ensure_session(app)`。

### 5.5 两层 SSO 的编排（`sso.rs`）

- `sso::login(app, Net::AtrustPanweb, captcha)` 现有代码基本可直接工作：`route_url(SSO_LOGIN_URL, net)` 会自动变成 mapped SSO 地址，表单/验证码逻辑完全一致（同一套 CAS）。唯一前置条件是先保证载体会话有效。
- 载体的 ticket 收割（§3.2）需要**直接** SSO 登录。建议单独一个小的 direct-CAS helper（复用 `build_login_params`/`detect_captcha`/`captcha::recognize_async`），在临时或独立的 `sso:atrust_carrier` 状态下完成，截获 ticket 后不消费跳转。
- 不要把两层的 cookie 混在同一个 `sso:direct` 状态里理解；持久化键建议：
  - `sso:atrust_panweb` —— 载体会话 + mapped 业务 cookie（同一个 Jar）；
  - 直接 SSO 的 CASTGC 可以也放进这个 Jar（`sso.buaa.edu.cn` host-only，互不冲突），方便静默续期。
- 当前实现中，载体层手动验证码状态单独存于 `sso_pending:atrust_carrier`，业务层仍使用 `sso_pending:atrust_panweb`；两层验证码互不覆盖。

### 5.6 各业务模块

`boya.rs` / `ygdk.rs` / `td.rs` / `classroom.rs` 不需要感知 aTrust 的存在，只要：

- `route_url`/`from_webvpn_url` 正确；
- `is_auth_wall` 正确；
- `classroom.rs` 的 `host_port`/`is_allowed_login_hop` 走逆变换后校验（已经是这个结构）。

注意 `classroom.rs` 的 `fetch_sign_timestamp` 里 `net == Net::Direct` 时走 8081，否则走 8347——aTrust 模式下 8081 和 8347 都实测可达，无需特殊分支。

### 5.7 前端/设置

- 网络模式下拉新增 `atrust_panweb`（显示名“aTrust VPN（vpn.buaa.edu.cn）”）。
- 旧配置里的 `vpn_buaa` 值已不再作为别名；无法反序列化时 `App::net()` 回退默认 `webvpn`。

## 6. 会话持久化与失效处理建议

- Jar 整体序列化进 `session:sso:atrust_panweb`（现有机制）。
- 另外在 `kv` 里存 `atrust` 的 `{device_id}`，保持 reportEnv 设备指纹稳定。
- 失效判定（任一命中即重登载体）：
  - 业务请求落到 portal shortcut；
  - `authConfig?mod=1` 返回 `isLogin != 1` 或 HTTP 401/403；
  - verify 链最终未回到 mapped 域。
- 重登顺序：先尝试静默路径（直接 SSO CASTGC 取新 ticket → §3.3–3.6）；静默失败再走完整 CAS 表单（可能出验证码，复用现有 captcha 通知/手动输入机制）。
- **不要**并发跑两次载体登录：和 `sso::login` 一样需要锁（可以直接复用 `app.auth`）。

## 7. 验证计划（实现后按序执行）

只读探针先行，写操作最后：

1. 单元测试：§2.3 表格正/逆 roundtrip；含 `--` 转义用例（如 ` Beck-online` 类带连字符域名的构造，不一定要真实存在）。
2. `GET https://sso-buaa-edu-cn-s.vpn.buaa.edu.cn:8118/login`：未登录载体 → 应落 shortcut；登录载体后 → 200 真实 CAS 页。
3. authConfig `isLogin` 状态机：登录前 0 → authCheck 后 1。
4. mapped SSO 登录后检查 Jar 中该子域出现 `CASTGC`（只查存在性，不打印值）。
5. 博雅：`/sscv/cas/login` 跳转链出现 `token=`。
6. 阳光打卡：OAuth 链最终 fragment 含 32 位 code；`campusAppLogin` 返回 `uid/token`。
7. iclass：8346 跳转链回 mapped iclass 且非 CAS 页；8347/8081 返回 JSON。
8. 健康云：`/index.php` 最终到 `/main.php`。
9. 会话复用：重启进程，用持久化 cookie 直接访问 mapped SSO 不落 shortcut。

## 8. 已知的坑（务必逐条对照）

1. **auth/cas 必须 canonical**：`https://vpn.buaa.edu.cn/passport/v1/auth/cas?sfDomain=cas74102&ticket=...`，不带 `:443`、不带 shared params。照抄 CAS Location（带 `:443`）→ shortcut `err_info`；拼接 `clientType` 等 → 401。
2. ticket 一次性：截获后只能消费一次，任何调试性重复请求都会烧掉它。
3. CAS 验证码每次 fetch 都刷新答案，只能用最后一次抓取的图片（现有 `captcha.rs` 注释已说明）；不要为“看清一点”重复抓图。
4. 两层 SSO 独立：直接 SSO 的 CASTGC 对 mapped 域无效，反之亦然。
5. PANWEB 对 HTML 有注入（`sf-webproxy` 脚本），不要用整页 byte 对比做测试断言；用 title/marker/状态机判断。
6. IPv4 不要加 `-v46` 后缀（实测 502）；`-v46/-v6` 是 IPv6 相关形式。
7. `Url::port()` 的 None/Some 语义刚好对应“是否非默认显式端口”，不要自己再判一次 443/80。
8. 逆变换必须先处理 `-s` 再处理 `-port-p`（构造时 port 后缀在前、`-s` 在后）。
9. PANWEB 只覆盖 Web 流量；若未来有非 HTTP 需求，本路线不适用。
10. aTrust 是私有协议，学校升级可能改变行为；所有形状判断（`data` 存在性、`isLogin`、shortcut 检测）要写成防御式的，失败时给出可读错误而不是 panic。

## 9. 实测证据附录（2026-12-18）

- 资源模型：305 个应用中 108 个 `PANWEB`；博雅、健康云均为 `WEB/PANWEB`；`sso`、iclass:8188 为 `L3VPN`；全局 `panConf.enable=true`。
- zju-connect 裸隧道：`sso` 200；`bykc/ygdk/uc` CONNECT 500；iclass 8346/8347/8081 通。证明裸隧道不完整。
- PANWEB 未登录载体：访问 mapped SSO → verify → portal shortcut（约 5.8 KB loading）。
- 完整登录链后：mapped SSO 200 真实 CAS 页；CAS 表单提交后健康云 `main.php`（约 113 KB）、阳光打卡 uid/token、博雅 token、iclass 各端口真实响应。
- e1 对照：仅健康云/uc/app 可用，博雅是跳转出站而非代理，ygdk/iclass 全部未授权 —— 不作为完整路线。
- d 对照：wengine 全目标通过，仍是主路线。

## 10. 参考实现线索

- zju-connect Go 源码（仅作协议参考，不要照抄隧道部分）：`client/atrust/auth/cas.go`、`request.go`、`device.go`。
- aTrust 门户前端：`/portal/old/jssdk/shortcut_api.js`（reportEnv 的浏览器形态）、`/portal/old/shortcut_main.js`（登录编排）、`app.*.js`（PANWEB rewriteAddress 算法与 panConf 合成）。
