# autoBUAA agent notes

## Verification

```bash
cargo test --manifest-path backend/Cargo.toml
cargo clippy --manifest-path backend/Cargo.toml --all-targets   # must be warning-free
cargo fmt --manifest-path backend/Cargo.toml                    # rustfmt.toml
npm --prefix frontend test
npm --prefix frontend run build   # includes type checking
```

## Layout

Backend is a single Rust binary (`backend/`, axum + tokio + rusqlite). It serves `frontend/dist` and `/api/v1`.

- `src/buaa/`: upstream adapters (login/VPN session + cookie jar in `mod.rs`, `webvpn`, `sso`, `ibuaa`, `captcha`, `classroom`, `boya`, `ygdk`, `td`). Only session/account state is written from here.
- Network routes: `direct`, `webvpn` (d.buaa.edu.cn), and `atrust_panweb` (vpn.buaa.edu.cn Sangfor aTrust PANWEB). URL rewriting lives in `webvpn.rs`; carrier login and verify handshake live in `atrust.rs` (reference: `docs/atrust-panweb.md`). `sso::login` ensures the carrier session before layer-2 CAS; `Http::send` transparently completes PANWEB verify redirects.
- `sso::login` holds `app.auth` for its whole run so concurrent module logins don't rotate each other's captcha/execution. Image captchas are solved offline (`captcha.rs`, model in `backend/assets/captcha/`) before the manual prompt.
- `sso::login` first tries `ibuaa::try_login` (i北航 native protocol on qywx.buaa.edu.cn with an `mc-wx` bridge into the unified login session), which avoids the password form and captcha. The native ticket is encrypted in kv `session:ibuaa` and the in-memory session lives in `App.ibuaa`; any failure falls back to the plain login flow. Ticket renewal happens before password login; the ticket is discarded when plain login rejects credentials or account settings change. Native sessions are mutually exclusive between Windows i北航 clients.
- Classroom sign-in (`classroom::scan_sign` / `auto_sign`): `scan-sign` uses a QR `code`; `auto-sign` (免授权签到) gets the iClass authorization `code` from `ibuaa::authorize_url` instead. Both then call `get_sign_secret.action` and submit `stu_scan_sign.action` with a signature. When classroom `auto_sign` is on (default), `sync_classroom` plans `classroom.auto_signin` windows around class time and polls inside them; `tasks::classroom_sign` handles them and marks the cached course signed.
- `src/scheduler.rs`: triggers (interval/daily/window), schedule upsert, claim/execute/finalize loop. Business-agnostic.
- `src/notify.rs`: deduplicated notification events, rules, Bark delivery with retries.
- `src/modules.rs`: module settings, `reconcile` (fixed refresh schedules per module; no on/off switch), platform syncs that plan reminders/windows via `CourseRefresh`. Refresh cadence is defined per module in `refresh_plan`; boya reservations poll inside the selection window.
- `src/tasks.rs`: `TaskType` and task handlers (syncs, classroom auto sign, boya reserve/sign).
- `src/api/`: `mod.rs` (auth, account, network, modules, tasks, notifications, health), `campus.rs` (classroom, boya, ygdk, td).
- Storage (`src/db.rs`): one local database file. Config/state live in the `kv` table as serialized values (`account`, `module:<name>`, `bark`, `network_mode`, `session:<domain>` encrypted, `snapshot:*`, course caches); `schedules`, `executions`, `notifications`, `notification_rules`, `admin_sessions` are tables. Times are stored as epoch timestamps; API returns Shanghai time strings.
- Schema changes: edit `SCHEMA` with `CREATE ... IF NOT EXISTS`; there is no migration framework — delete the data directory to reset.
- Never hold `app.db.conn()` while calling `app.net()` / `app.account()` / `app.db.get()` — the connection mutex is not re-entrant.
- Frontend UI uses stock components in `frontend/src/components/ui/` and `@lucide/vue` icons; don't hand-edit those files, restyle via `class` props or theme variables in `style.css`. Copy additional component sources from the shadcn-vue registry (replace `from "cn"` with `from "@/lib/utils"`).
- Feedback from user actions goes through `toast`; `useAction` toasts thrown errors automatically. `Alert` (with `AlertDescription`) is only for persistent state such as load failures or a module's `last_error`.
- Frontend views map to the nav tabs: `CampusView` (校园事务), `ActivityView` (执行记录), `SettingsView` (设置). Display labels and formatters live in `frontend/src/lib/format.ts`.
