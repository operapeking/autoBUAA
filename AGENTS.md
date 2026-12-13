# autoBUAA agent notes

## Verification

```bash
cargo test --manifest-path backend/Cargo.toml
cargo clippy --manifest-path backend/Cargo.toml --all-targets   # must be warning-free
cargo fmt --manifest-path backend/Cargo.toml                    # rustfmt.toml: 120 cols
npm --prefix frontend test
npm --prefix frontend run build   # includes vue-tsc type checking
```

## Layout

Backend is a single Rust binary (`backend/`, axum + tokio + rusqlite). It serves `frontend/dist` and `/api/v1`.

- `src/buaa/`: upstream adapters (SSO/WebVPN session + cookie jar in `mod.rs`, `webvpn`, `sso`, `classroom`, `boya`, `ygdk`, `td`). Only session/account state is written from here.
- `src/scheduler.rs`: triggers (interval/daily/window), schedule upsert, claim/execute/finalize loop. Business-agnostic.
- `src/notify.rs`: deduplicated notification events, rules, Bark delivery with retries.
- `src/modules.rs`: module settings, `reconcile` (fixed refresh schedules per module; no on/off switch), platform syncs that plan reminders/windows via `CourseRefresh`. Refresh cadence: classroom/boya hourly, ygdk daily at `reminder_time`, td daily; boya reservations poll every 10 minutes inside the selection window.
- `src/tasks.rs`: `TaskType` and task handlers (syncs, boya reserve/sign).
- `src/api/`: `mod.rs` (auth, account, network, modules, tasks, notifications, health), `campus.rs` (classroom, boya, ygdk, td).
- Storage (`src/db.rs`): one SQLite file. Config/state live in the `kv` table as JSON (`account`, `module:<name>`, `bark`, `network_mode`, `session:<domain>` encrypted, `snapshot:*`, course caches); `schedules`, `executions`, `notifications`, `notification_rules`, `admin_sessions` are tables. Times are UTC epoch milliseconds; API returns Shanghai ISO strings.
- Schema changes: edit `SCHEMA` with `CREATE ... IF NOT EXISTS`; there is no migration framework and old (Python) databases are not read.
- Never hold `app.db.conn()` while calling `app.net()` / `app.account()` / `app.db.get()` — the connection mutex is not re-entrant.
- Frontend UI uses stock shadcn-vue (new-york-v4) components in `frontend/src/components/ui/` and `@lucide/vue` icons; don't hand-edit those files, restyle via `class` props or theme variables in `style.css`. The `shadcn-vue` CLI's dependency install currently fails here, so copy component sources from `https://www.shadcn-vue.com/r/styles/new-york-v4/<name>.json` (replace `from "cn"` with `from "@/lib/utils"`).
- Feedback from user actions (success, failure, validation) goes through `toast` from `vue-sonner`; `useAction` toasts thrown errors automatically. `Alert` (with `AlertDescription`) is only for persistent state such as load failures or a module's `last_error`.
- Frontend views map to the nav tabs: `CampusView` (校园事务), `ActivityView` (执行记录), `SettingsView` (设置). Display labels and formatters live in `frontend/src/lib/format.ts`.
