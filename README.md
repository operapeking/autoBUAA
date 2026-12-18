# autoBUAA

北航校园事务自动化服务，支持课堂签到、博雅课程预约报名、自主签到签退、阳光打卡提醒、体能锻炼查询与 Bark 推送。

## 功能

| 业务 | 提醒 | 自动操作 |
| --- | --- | --- |
| 课堂签到 | 支持提前提醒 | 同步今日课表，支持课程签到码、扫码授权与自动签到 |
| 博雅课程 | 支持选课、签到与签退提醒 | 自动预约报名并在选课时段内重试，成功后推送通知；已选课程在签到签退时段内自动完成 |
| 阳光打卡 | 按配置时间提醒 | 查询学期与当前进度 |
| 体能锻炼 | — | 查询当前学期各类锻炼记录，支持手动刷新 |

连接校园账号后，各业务按固定计划自动更新。课堂签到与博雅课程可关闭自动签到并保留提醒；提醒开关与提前量、阳光打卡提醒时间、体能锻炼目标可配置。任务结果与验证码提醒始终发送。

系统根据课表与课程时段安排提醒和自动任务，课程取消、时间变更或完成签到后撤销相应待执行安排。

博雅课程支持预约与取消预约，校区过滤默认开启，已选课程保留显示。报名成功通知需要启用并配置 Bark 通道。

任务和通知保存在本地数据库，服务重启后恢复。提醒按事件去重，提交超时后查询平台状态确认结果。校园事务支持手动刷新，执行记录展示任务、通知与计划。

## 部署

```bash
docker compose up -d
```

Compose 默认拉取 `ghcr.io/operapeking/autobuaa:latest` 镜像（推送 `main` 分支或 `v*` tag 时，GitHub Actions 先运行后端与前端测试，然后构建并推送镜像）。私有镜像需先 `docker login ghcr.io`；本地构建使用 `docker compose up -d --build`。

部署后需配置管理员密码、校园账号与通知。

校内使用校园网连接，校外可使用 WebVPN（d.buaa.edu.cn）或 aTrust VPN（vpn.buaa.edu.cn，PANWEB）。登录优先使用 i北航原生通道，失败时使用统一认证；图形验证码自动识别，仍未通过时提示人工处理。i北航 Windows 端之间互斥，autoBUAA 登录会使其他 Windows 端（如电脑上的 i北航/企业微信客户端）的会话下线，反之亦然。课堂签到支持课程签到码（智慧北航 App 扫码）、企业微信授权扫码和免授权签到。业务时间采用北京时间。

## 环境变量

| 变量 | 默认值 | 用途 |
| --- | --- | --- |
| `AUTOBUAA_DATA_DIR` | `./data`，容器内 `/data` | 数据持久化目录 |
| `AUTOBUAA_PORT` | `8080` | Docker Compose 对外端口 |
| `AUTOBUAA_BIND` | `0.0.0.0:8080` | 服务监听地址 |
| `AUTOBUAA_LOG_LEVEL` | `info` | 日志等级（`debug` / `info` / `warn` / `error`） |
| `AUTOBUAA_COOKIE_SECURE` | `false` | 反向代理启用安全 Cookie 时设为 `true` |
| `AUTOBUAA_FRONTEND_DIST_DIR` | `frontend/dist` | 前端构建产物目录 |

日志输出到标准输出，Docker 部署日志使用 `docker compose logs` 获取。日志不记录密码、令牌与 Bark 密钥。

## 数据与备份

`data/autobuaa.sqlite3` 保存账号、业务设置、计划、执行记录及通知记录；`data/secret.key` 加密校园密码、会话与 Bark 密钥。执行记录与通知记录定期清理。

备份前停止服务，保存整个 `data` 目录。恢复时同时恢复数据库与密钥。

```bash
docker compose stop
tar -czf autobuaa-backup.tar.gz ./data
docker compose start
```

如需重置数据或数据结构变化，停止服务后删除 `data` 目录并重新配置：

```bash
docker compose stop
rm -rf ./data
docker compose start
```

本地重新构建并启动：

```bash
docker compose up -d --build
```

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
