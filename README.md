# autoBUAA

北航校园事务自动化服务，支持课堂签到、博雅课程预约报名、提醒与自主签到签退、阳光打卡进度提醒、体能锻炼状态查询，以及 Bark 推送。

## 功能

| 业务 | 提醒 | 自动操作 |
| --- | --- | --- |
| 课堂签到 | 默认提前 15 分钟提醒 | 每小时更新今日课表，支持课程码签到与扫码授权签到 |
| 博雅课程 | 默认提前 5 分钟提醒选课，提前 15 分钟提醒签到和签退 | 预约课程在选课开始时自动报名，未成功则在报名时段内每 10 分钟重试，成功后发送 Bark 通知；已选自主签到课程在规定窗口内签到、签退 |
| 阳光打卡 | 默认每天 18:00 查询进度，学期和本周均低于平台目标时发送提醒 | 查询学期和本周完成次数 |
| 体能锻炼 | — | 每天查询健康云当前学期 TD 合计、考勤机、活动转换及奔跑在北航次数，支持手动刷新 |

连接校园账号后，各业务按固定计划自动更新。博雅课程支持关闭自动签到与签退并保留提醒。阳光打卡提醒时间、课程提醒的开关和提前分钟数均可配置；任务成功、失败、结果待确认和验证码提醒始终发送。

体能锻炼学期目标默认 32 次，可在模块设置中调整，达到目标后显示“已达标”。

课堂课表和博雅课程每小时更新，阳光打卡和体能锻炼每天更新。系统根据课表安排提醒，在博雅自主签到和签退时段内每 30 秒尝试一次，成功后停止尝试。课程取消、时间变更或完成签到后，系统撤销相应待执行安排。

博雅课程支持预约和取消预约，选课截止后停止报名。校区过滤默认开启，根据账号校区筛选课程与选课提醒；已选课程保留显示。关闭过滤后显示全部校区课程并接收相应提醒。报名成功通知需要启用并配置 Bark 通道。

任务和通知保存在 SQLite 中，服务重启后恢复。提醒按事件防重；提交超时后查询平台状态确认结果。校园事务支持手动刷新各项业务。执行记录支持按业务筛选任务记录、通知记录和任务计划。前端每 10 秒获取当前业务的最新状态，页面重新获得焦点时更新。

## 部署

```bash
docker compose up -d
```

Compose 默认拉取 `ghcr.io/operapeking/autobuaa:latest` 镜像（推送 `main` 分支或 `v*` tag 时，GitHub Actions 先运行后端与前端测试，然后构建并推送镜像）。私有镜像需先 `docker login ghcr.io`；本地构建改用 `docker compose up -d --build`。

访问 `http://<服务器IP>:8080`，设置管理员密码。在“设置”中保存并连接校园账号，配置 Bark 通知。连接成功后各业务立即更新。

校内使用校园网连接；校外使用 WebVPN（d.buaa.edu.cn）。`vpn.buaa.edu.cn` 已升级为 aTrust 2.0，不再支持，旧设置会自动按 WebVPN 处理。登录优先走 i北航原生通道（不经过密码表单，通常无需验证码；票据加密保存，可免密码续期），失败时回退到统一认证，遇到图形验证码先用内置的 ddddocr 模型自动识别（最多 3 次），仍未通过才通知手动输入。注意：i北航 Windows 端之间互斥，autoBUAA 登录会让其他 Windows 端（如电脑上的 i北航/企业微信客户端）的会话下线，反之亦然。课堂签到除课程签到码（智慧北航 App 扫码）和企业微信授权扫码外，还支持“免授权签到”：直接用 i北航原生会话换取 iClass 授权码并完成签名提交，无需扫码授权。业务时间采用北京时间。

## 环境变量

| 变量 | 默认值 | 用途 |
| --- | --- | --- |
| `AUTOBUAA_DATA_DIR` | `./data`，容器内 `/data` | 数据持久化目录 |
| `AUTOBUAA_PORT` | `8080` | Docker Compose 对外端口 |
| `AUTOBUAA_BIND` | `0.0.0.0:8080` | 服务监听地址 |
| `AUTOBUAA_LOG_LEVEL` | `info` | 日志等级（`debug` / `info` / `warn` / `error`） |
| `AUTOBUAA_COOKIE_SECURE` | `false` | HTTPS 部署可设为 `true` |
| `AUTOBUAA_FRONTEND_DIST_DIR` | `frontend/dist` | 前端构建产物目录 |

日志输出到标准输出，Docker 部署使用 `docker compose logs` 查看。日志不记录密码、令牌与 Bark 密钥。

## 数据与备份

`data/autobuaa.sqlite3` 保存账号、业务设置、计划、执行记录及通知记录；`data/secret.key` 加密校园密码、会话与 Bark 密钥。执行记录与通知记录保留 60 天。

备份前停止服务，保存整个 `data` 目录。恢复时同时恢复数据库与密钥。

```bash
docker compose stop
tar -czf autobuaa-backup.tar.gz ./data
docker compose start
```

升级时重新构建并启动。

```bash
docker compose up -d --build
```

0.2 版本改用 Rust 实现，不读取旧版（Python）的 `autobuaa.db`，升级后需重新设置管理员密码、校园账号与 Bark 通知。旧文件 `autobuaa.db*`、`captcha/`、`logs/`、`photos/` 可以删除。

## 本地开发

后端为 Rust（`backend/`），前端为 Vue（`frontend/`）。

```bash
cargo test --manifest-path backend/Cargo.toml
npm --prefix frontend ci
npm --prefix frontend run build
npm --prefix frontend test
```

```bash
cargo run --manifest-path backend/Cargo.toml
npm --prefix frontend run dev
```
