from __future__ import annotations

from typing import Any

from app.api.deps import require_admin, run_module_sync, upstream_errors
from app.buaa.classroom import ClassroomClient
from app.container import AppContainer
from app.core.network import read_network_mode
from app.core.time import format_shanghai_iso
from app.db.models import ClassroomCourseCache
from app.modules.services import sync_classroom_today
from fastapi import APIRouter, Body, Depends

router = APIRouter(prefix="/classroom", tags=["classroom"])


def _sync(container: AppContainer):
    return sync_classroom_today(
        container.session_factory,
        container.session_mgr,
        container.registry,
        container.clock,
    )


@router.get("/courses")
def list_courses(
    date: str | None = None, container: AppContainer = Depends(require_admin)
) -> dict[str, Any]:
    target_date = date or container.clock.now_shanghai().strftime("%Y%m%d")
    with container.session_factory() as session:
        rows = (
            session.query(ClassroomCourseCache)
            .filter_by(course_date=target_date)
            .order_by(ClassroomCourseCache.class_begin_time.asc())
            .all()
        )
        return {
            "date": target_date,
            "courses": [
                {
                    "course_sched_id": r.course_sched_id,
                    "course_name": r.course_name,
                    "class_begin_time": r.class_begin_time,
                    "class_end_time": r.class_end_time,
                    "sign_status": r.sign_status,
                    "signed": r.sign_status == 1,
                    "synced_at": format_shanghai_iso(r.synced_at),
                }
                for r in rows
            ],
        }


@router.post("/sync")
async def sync_courses(
    container: AppContainer = Depends(require_admin),
) -> dict[str, Any]:
    courses = await run_module_sync(container, "classroom", lambda: _sync(container))
    return {"ok": True, "count": len(courses)}


@router.get("/signin-qr/{course_sched_id}")
async def signin_qr(
    course_sched_id: str, container: AppContainer = Depends(require_admin)
) -> dict[str, Any]:
    client = ClassroomClient(
        container.session_mgr, read_network_mode(container.session_factory)
    )
    with upstream_errors():
        qr = await client.get_sign_qr(course_sched_id)
    return {"qr_url": qr.qr_url, "timestamp": qr.timestamp}


@router.post("/scan-auth")
async def scan_auth_start(
    container: AppContainer = Depends(require_admin),
) -> dict[str, Any]:
    client = ClassroomClient(
        container.session_mgr, read_network_mode(container.session_factory)
    )
    with upstream_errors():
        session = await client.start_scan_auth()
    return {"key": session.key, "qr_png": session.qr_png_base64}


@router.get("/scan-auth/{key}")
async def scan_auth_poll(
    key: str,
    last_status: str | None = None,
    container: AppContainer = Depends(require_admin),
) -> dict[str, Any]:
    client = ClassroomClient(
        container.session_mgr, read_network_mode(container.session_factory)
    )
    with upstream_errors():
        result = await client.poll_scan_auth(key, last_status)
    return {"status": result.status, "auth_code": result.auth_code}


@router.post("/scan-sign/{course_sched_id}")
async def scan_sign(
    course_sched_id: str,
    code: str = Body(..., embed=True),
    container: AppContainer = Depends(require_admin),
) -> dict[str, Any]:
    client = ClassroomClient(
        container.session_mgr, read_network_mode(container.session_factory)
    )
    date_str = container.clock.now_shanghai().strftime("%Y%m%d")
    async with container.scheduler.module_lock("classroom"):
        with upstream_errors():
            res = await client.scan_sign(course_sched_id, code, date_str)
            await _sync(container)
    return {
        "ok": res.success,
        "already_signed": res.already_signed,
        "message": res.message,
    }
