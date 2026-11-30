# BUAA iClass classroom sign-in adapter.
from __future__ import annotations

import base64
import hashlib
import hmac
import json
import re
import secrets
import string
from dataclasses import dataclass
from typing import Any
from urllib.parse import parse_qs, urlencode, urljoin, urlparse

import httpx

from .exceptions import (
    BuaaError,
    BusinessTerminalError,
    OutcomeUnknownError,
    SessionExpiredError,
    parse_int,
)
from .sso import BuaaSessionManager, looks_like_login_page
from .webvpn import (
    from_webvpn_url,
    is_vpn_gateway_url,
    route_url,
)

SIGNIN_ENTRY_URL = "https://iclass.buaa.edu.cn:8346/?type=jumpMyCenter"
SIGNIN_LOGIN_URL = "https://iclass.buaa.edu.cn:8347/app/user/login.action"
SIGNIN_TODAY_URL = (
    "https://iclass.buaa.edu.cn:8347/app/course/get_stu_course_sched.action"
)
SIGNIN_SCAN_URL = (
    "http://iclass.buaa.edu.cn:8081/eschool/app/course/stu_scan_sign.action"
)
SIGNIN_TIMESTAMP_DIRECT_URL = (
    "http://iclass.buaa.edu.cn:8081/app/common/get_timestamp.action"
)
SIGNIN_TIMESTAMP_VPN_URL = (
    "https://iclass.buaa.edu.cn:8347/app/common/get_timestamp.action"
)

# WeCom-local (privatized) scan-sign auth: the QR code itself cannot be generated
# inside this program, so the user scans once and we finish the sign server-side.
QYWX_BASE_URL = "https://qywx.buaa.edu.cn"
SCAN_AUTH_APPID = "ww11558f83e7dcb7cb"
SCAN_AUTH_AGENTID = "1000191"
SCAN_AUTH_STATE = "STATE"
SCAN_SECRET_URL = "https://iclass.buaa.edu.cn:8346/app/course/get_sign_secret.action"
SCAN_SUBMIT_URL = "https://iclass.buaa.edu.cn:8346/app/course/stu_scan_sign.action"
SCAN_SIGN_PREFIX = "JYDSIGN"
SCAN_SIGN_ACTION = "stu_scan_sign"
_SCAN_NONCE_ALPHABET = string.ascii_letters + string.digits
_JSONP_RE = re.compile(r"^[^(]*\((.*)\)\s*;?\s*$", re.DOTALL)


@dataclass
class ClassroomCourse:
    course_sched_id: str
    course_name: str
    class_begin_time: str
    class_end_time: str
    sign_status: int
    raw: dict[str, Any]

    @property
    def signed(self) -> bool:
        return self.sign_status == 1


@dataclass
class ClassroomSignResult:
    success: bool
    already_signed: bool
    message: str


@dataclass
class ClassroomSignQr:
    qr_url: str
    timestamp: int


@dataclass
class ScanAuthQr:
    key: str
    qr_png_base64: str


@dataclass
class ScanAuthStatus:
    status: str
    auth_code: str | None = None


def _is_success_status(value: Any) -> bool:
    return value in (0, 200, "0", "200") or (
        isinstance(value, str) and value.lower() == "success"
    )


def _is_empty_status(value: Any) -> bool:
    return value in (2, "2")


def _action_status(value: Any) -> int | None:
    if isinstance(value, str) and value.lower() == "success":
        return 0
    return parse_int(value)


def _is_allowed_login_hop(url_str: str) -> bool:
    try:
        direct = from_webvpn_url(url_str)
        parsed = urlparse(direct)
        host = (parsed.hostname or "").lower()
        if parsed.scheme != "https":
            return False
        if host == "iclass.buaa.edu.cn":
            return parsed.port in (None, 443, 8346, 8347)
        if host == "sso.buaa.edu.cn":
            return parsed.port in (None, 443)
        return False
    except Exception:
        return False


def _final_url_is_auth(url_str: str) -> bool:
    if is_vpn_gateway_url(url_str):
        return True
    try:
        direct = from_webvpn_url(url_str)
        parsed = urlparse(direct)
        host = (parsed.hostname or "").lower()
        return host in {"sso.buaa.edu.cn", "d.buaa.edu.cn", "vpn.buaa.edu.cn"}
    except Exception:
        return True


def _extract_login_name(url_str: str) -> str | None:
    try:
        direct = from_webvpn_url(url_str)
        parsed = urlparse(direct)
        qs = parse_qs(parsed.query)
        for key, vals in qs.items():
            if key.lower() == "loginname" and vals and vals[0].strip():
                return vals[0].strip()
    except Exception:
        pass
    return None


def _parse_jsonp(text: str) -> dict[str, Any] | None:
    match = _JSONP_RE.match(text.strip())
    if not match:
        return None
    try:
        data = json.loads(match.group(1))
    except ValueError:
        return None
    return data if isinstance(data, dict) else None


def parse_today_courses(payload: dict[str, Any]) -> list[ClassroomCourse]:
    status = payload.get("STATUS")
    if _is_empty_status(status):
        return []
    if not _is_success_status(status):
        raise SessionExpiredError(f"课堂接口返回非成功状态: {status!r}")
    rows = payload.get("result") or []
    courses: list[ClassroomCourse] = []
    for row in rows:
        if not isinstance(row, dict):
            continue
        cid = str(row.get("courseSchedId") or row.get("id") or "").strip()
        if not cid:
            continue
        sign_status = parse_int(row.get("signStatus"))
        courses.append(
            ClassroomCourse(
                course_sched_id=cid,
                course_name=str(row.get("courseName") or ""),
                class_begin_time=str(row.get("classBeginTime") or ""),
                class_end_time=str(row.get("classEndTime") or ""),
                sign_status=sign_status if sign_status is not None else 0,
                raw=row,
            )
        )
    return courses


class ClassroomClient:
    """Adapter for BUAA iClass classroom schedule query and sign-in."""

    def __init__(
        self, session_mgr: BuaaSessionManager, network_mode: str = "webvpn"
    ) -> None:
        self.session_mgr = session_mgr
        self.network_mode = network_mode

    @property
    def _state_key(self) -> str:
        return f"iclass:{self.network_mode}"

    async def _ensure_credential(self, force_refresh: bool = False) -> tuple[str, str]:
        if not force_refresh:
            cached = self.session_mgr.load_domain_state(self._state_key)
            if cached.get("user_id") and cached.get("session_id"):
                return str(cached["user_id"]), str(cached["session_id"])

        async with self.session_mgr.build_http_client(
            self.network_mode, follow_redirects=False
        ) as client:
            login_name = await self._resolve_login_name(client)
            login_url = route_url(SIGNIN_LOGIN_URL, self.network_mode)
            resp = await client.get(
                login_url,
                params={
                    "password": "",
                    "phone": login_name,
                    "userLevel": "1",
                    "verificationType": "2",
                    "verificationUrl": "",
                },
            )
            if resp.status_code != 200:
                raise BuaaError(f"课堂业务登录失败 (HTTP {resp.status_code})")
            data = resp.json()
            if not _is_success_status(data.get("STATUS")):
                raise BuaaError("课堂业务登录返回失败状态")
            result = data.get("result") or {}
            user_id = str(result.get("id") or "").strip()
            session_id = str(result.get("sessionId") or "").strip()
            if not user_id or not session_id:
                raise BuaaError("课堂登录响应缺少 user_id 或 sessionId")
            self.session_mgr.save_domain_state(
                self._state_key,
                {"user_id": user_id, "session_id": session_id},
            )
            return user_id, session_id

    async def _resolve_login_name(self, client: httpx.AsyncClient) -> str:
        current = route_url(SIGNIN_ENTRY_URL, self.network_mode)
        for _ in range(8):
            found = _extract_login_name(current)
            if found:
                return found
            resp = await client.get(current)
            final_url = str(resp.url)
            found = _extract_login_name(final_url)
            if found:
                return found
            if looks_like_login_page(resp.text) or is_vpn_gateway_url(final_url):
                raise SessionExpiredError("SSO 会话未建立或已过期")
            if not _is_allowed_login_hop(final_url):
                raise BuaaError("课堂签到登录跳转到未允许的主机")
            location = resp.headers.get("location")
            if not location:
                break
            next_url = urljoin(final_url, location)
            found = _extract_login_name(next_url)
            if found:
                return found
            if is_vpn_gateway_url(next_url):
                raise SessionExpiredError("WebVPN 会话未建立或已过期")
            if not _is_allowed_login_hop(next_url):
                raise BuaaError("课堂签到登录跳转到未允许的主机")
            current = route_url(from_webvpn_url(next_url), self.network_mode)
        raise SessionExpiredError(
            "无法从课堂跳转流程解析 loginName，可能需要重新登录 SSO"
        )

    async def get_today_courses(self, date_str: str) -> list[ClassroomCourse]:
        """Query courses for YYYYMMDD, automatically refreshing SSO/iClass session once if expired."""
        for attempt in range(2):
            try:
                user_id, session_id = await self._ensure_credential(
                    force_refresh=(attempt > 0)
                )
            except SessionExpiredError:
                await self.session_mgr.login_sso(network_mode=self.network_mode)
                user_id, session_id = await self._ensure_credential(force_refresh=True)

            async with self.session_mgr.build_http_client(
                self.network_mode, follow_redirects=True
            ) as client:
                url = route_url(SIGNIN_TODAY_URL, self.network_mode)
                resp = await client.get(
                    url,
                    params={"id": user_id, "dateStr": date_str},
                    headers={"sessionId": session_id},
                )
                if resp.status_code != 200 or _final_url_is_auth(str(resp.url)):
                    self.session_mgr.clear_domain_state(self._state_key)
                    if attempt == 0:
                        await self.session_mgr.login_sso(network_mode=self.network_mode)
                        continue
                    raise SessionExpiredError("课堂课程查询认证失效")
                try:
                    data = resp.json()
                except Exception as exc:
                    raise BuaaError("课堂课程响应无法解析") from exc
                try:
                    return parse_today_courses(data)
                except SessionExpiredError:
                    self.session_mgr.clear_domain_state(self._state_key)
                    if attempt == 0:
                        continue
                    raise
        return []

    async def _confirmed_sign_success(
        self, course_sched_id: str, date_str: str
    ) -> ClassroomSignResult | None:
        """Best-effort readback after a sign write; negative results prove nothing."""
        try:
            courses = await self.get_today_courses(date_str)
        except (BuaaError, httpx.HTTPError):
            return None
        target = next(
            (c for c in courses if c.course_sched_id == course_sched_id), None
        )
        if target and target.signed:
            return ClassroomSignResult(
                success=True,
                already_signed=False,
                message="课堂签到成功（平台已确认）",
            )
        return None

    async def _failed_sign_result(
        self, course_sched_id: str, date_str: str
    ) -> ClassroomSignResult:
        confirmed = await self._confirmed_sign_success(course_sched_id, date_str)
        return confirmed or ClassroomSignResult(
            success=False, already_signed=False, message="签到未完成"
        )

    async def _unknown_sign_outcome(
        self,
        course_sched_id: str,
        date_str: str,
        message: str,
        cause: Exception | None = None,
    ) -> ClassroomSignResult:
        confirmed = await self._confirmed_sign_success(course_sched_id, date_str)
        if confirmed is not None:
            return confirmed
        error = OutcomeUnknownError(message)
        if cause is not None:
            raise error from cause
        raise error

    async def _fetch_sign_timestamp(self) -> int:
        timestamp_upstream = (
            SIGNIN_TIMESTAMP_DIRECT_URL
            if self.network_mode == "direct"
            else SIGNIN_TIMESTAMP_VPN_URL
        )
        timestamp_url = route_url(timestamp_upstream, self.network_mode)
        async with self.session_mgr.build_http_client(
            self.network_mode, follow_redirects=False
        ) as client:
            resp = await client.get(timestamp_url)

        if resp.is_redirect:
            target = urljoin(str(resp.url), resp.headers.get("location", ""))
            if _final_url_is_auth(target):
                raise SessionExpiredError("扫码签到时间戳接口认证失效")
            raise BuaaError(f"扫码签到时间戳接口异常跳转 (HTTP {resp.status_code})")
        if resp.status_code != 200:
            raise BuaaError(f"扫码签到时间戳接口失败 (HTTP {resp.status_code})")
        try:
            data = resp.json()
        except Exception as exc:
            raise BuaaError("扫码签到时间戳响应无法解析") from exc
        if not _is_success_status(data.get("STATUS")):
            raise BuaaError(f"扫码签到时间戳接口返回失败状态: {data.get('STATUS')!r}")
        timestamp_value = data.get("timestamp")
        result = data.get("result")
        if timestamp_value is None and isinstance(result, dict):
            timestamp_value = result.get("timestamp")
        timestamp = parse_int(timestamp_value)
        if timestamp is None or timestamp <= 0:
            raise BuaaError("扫码签到时间戳响应缺少有效 timestamp")
        return timestamp

    async def get_sign_qr(self, course_sched_id: str) -> ClassroomSignQr:
        """Build the current scan-sign QR payload using the platform timestamp."""
        course_sched_id = str(course_sched_id).strip()
        if not course_sched_id:
            raise BusinessTerminalError("课程安排 ID 为空")

        try:
            timestamp = await self._fetch_sign_timestamp()
        except SessionExpiredError:
            await self.session_mgr.login_sso(network_mode=self.network_mode)
            timestamp = await self._fetch_sign_timestamp()

        query = urlencode({"courseSchedId": course_sched_id, "timestamp": timestamp})
        return ClassroomSignQr(qr_url=f"{SIGNIN_SCAN_URL}?{query}", timestamp=timestamp)

    def _qywx_client(self) -> httpx.AsyncClient:
        """Client for the privatized WeCom gateway; public, never WebVPN-routed."""
        return httpx.AsyncClient(timeout=20.0, transport=self.session_mgr.transport)

    async def start_scan_auth(self) -> ScanAuthQr:
        """Issue a WeCom QR-login key and fetch its QR image for the user to scan."""
        params = {
            "appid": SCAN_AUTH_APPID,
            "agentid": SCAN_AUTH_AGENTID,
            "redirect_uri": SIGNIN_ENTRY_URL,
        }
        async with self._qywx_client() as client:
            key_resp = await client.get(
                f"{QYWX_BASE_URL}/wwopen/sso/getQRCodeKey", params=params
            )
            data = _parse_jsonp(key_resp.text)
            key = str((data or {}).get("qrcode_key") or "").strip()
            if (
                key_resp.status_code != 200
                or (data or {}).get("status") != "SUCC"
                or not key
            ):
                raise BuaaError("企业微信授权二维码获取失败")
            img_resp = await client.get(
                f"{QYWX_BASE_URL}/wwopen/sso/qrImg", params={"key": key}
            )
        if img_resp.status_code != 200 or not img_resp.content.startswith(b"\x89PNG"):
            raise BuaaError("企业微信授权二维码图片获取失败")
        return ScanAuthQr(
            key=key, qr_png_base64=base64.b64encode(img_resp.content).decode("ascii")
        )

    async def poll_scan_auth(
        self, key: str, last_status: str | None = None
    ) -> ScanAuthStatus:
        """Poll WeCom QR scan state; returns auth_code once the user confirms."""
        params = {"key": key}
        if last_status:
            params["lastStatus"] = last_status
        async with self._qywx_client() as client:
            resp = await client.get(
                f"{QYWX_BASE_URL}/wwopen/sso/l/qrConnect", params=params
            )
        data = _parse_jsonp(resp.text)
        if resp.status_code != 200 or data is None:
            raise BuaaError("企业微信扫码状态查询失败")
        auth_code = data.get("auth_code")
        return ScanAuthStatus(
            status=str(data.get("status") or ""),
            auth_code=str(auth_code) if auth_code else None,
        )

    async def _fetch_sign_secret(
        self, client: httpx.AsyncClient, code: str
    ) -> tuple[str, str]:
        secret_resp = await client.get(
            route_url(SCAN_SECRET_URL, self.network_mode), params={"code": code}
        )
        if secret_resp.is_redirect:
            raise SessionExpiredError("扫码签到密钥接口认证失效")
        if secret_resp.status_code != 200:
            raise BuaaError(f"扫码签到密钥接口失败 (HTTP {secret_resp.status_code})")
        try:
            data = secret_resp.json()
        except Exception as exc:
            raise BuaaError("扫码签到密钥响应无法解析") from exc
        if not _is_success_status(data.get("STATUS")):
            err = str(data.get("ERRMSG") or "")
            if "code" in err.lower() or "授权" in err:
                raise BusinessTerminalError("企业微信授权码已失效，请重新扫码授权")
            raise BuaaError(f"扫码签到密钥接口返回失败状态: {data.get('STATUS')!r}")
        result = data.get("result") if isinstance(data.get("result"), dict) else data
        taskid = str(result.get("taskid") or "").strip()
        sign_secret = str(result.get("signSecret") or "").strip()
        if not taskid or not sign_secret:
            raise BuaaError("扫码签到密钥响应缺少 taskid 或 signSecret")
        return taskid, sign_secret

    async def scan_sign(
        self, course_sched_id: str, code: str, date_str: str
    ) -> ClassroomSignResult:
        """Complete the WeCom scan-sign server-side using an OAuth code from scan auth."""
        code = str(code).strip()
        if not code:
            raise BusinessTerminalError("缺少企业微信授权码，请重新扫码授权")

        courses = await self.get_today_courses(date_str)
        target = next(
            (c for c in courses if c.course_sched_id == course_sched_id), None
        )
        if target is None:
            raise BusinessTerminalError("当日课表中未找到该课程安排")
        if target.signed:
            return ClassroomSignResult(
                success=True, already_signed=True, message="该课程已签到"
            )

        user_id, session_id = await self._ensure_credential()
        async with self.session_mgr.build_http_client(
            self.network_mode, follow_redirects=False
        ) as client:
            taskid, sign_secret = await self._fetch_sign_secret(client, code)
            timestamp = await self._fetch_sign_timestamp()
            nonce = "".join(secrets.choice(_SCAN_NONCE_ALPHABET) for _ in range(8))
            signature = hmac.new(
                sign_secret.encode("utf-8"),
                f"{SCAN_SIGN_PREFIX}{taskid}{nonce}{SCAN_SIGN_ACTION}".encode("utf-8"),
                hashlib.sha256,
            ).hexdigest()
            try:
                resp = await client.post(
                    route_url(SCAN_SUBMIT_URL, self.network_mode),
                    params={
                        "courseSchedId": course_sched_id,
                        "timestamp": timestamp,
                        "id": user_id,
                        "taskid": taskid,
                        "nonce": nonce,
                        "signature": signature,
                    },
                    headers={"sessionid": session_id},
                )
            except httpx.TimeoutException as exc:
                return await self._unknown_sign_outcome(
                    course_sched_id, date_str, "课堂签到请求超时，结果待确认", exc
                )

            if resp.is_redirect:
                redirect_target = urljoin(
                    str(resp.url), resp.headers.get("location", "")
                )
                if "error.jsp" in redirect_target:
                    confirmed = await self._confirmed_sign_success(
                        course_sched_id, date_str
                    )
                    if confirmed is not None:
                        return confirmed
                    raise BusinessTerminalError(
                        "学校拒绝了本次扫码签到提交，请确认签到仍在进行"
                    )
                return await self._unknown_sign_outcome(
                    course_sched_id,
                    date_str,
                    f"课堂签到异常跳转 (HTTP {resp.status_code})，结果待确认",
                )
            if resp.status_code != 200:
                return await self._unknown_sign_outcome(
                    course_sched_id, date_str, "课堂签到响应异常，结果待确认"
                )

            try:
                body = resp.json()
            except Exception as exc:
                return await self._unknown_sign_outcome(
                    course_sched_id, date_str, "课堂签到响应无法解析，结果待确认", exc
                )

            action = _action_status(body.get("STATUS"))
            if action is None:
                return await self._unknown_sign_outcome(
                    course_sched_id,
                    date_str,
                    f"课堂签到返回未知状态: {body.get('STATUS')!r}",
                )
            if action not in (0, 200):
                errmsg = str(body.get("ERRMSG") or "")
                if (
                    "过期" in errmsg
                    or "时间" in errmsg
                    or "timestamp" in errmsg.lower()
                ):
                    confirmed = await self._confirmed_sign_success(
                        course_sched_id, date_str
                    )
                    if confirmed is not None:
                        return confirmed
                    raise BusinessTerminalError(errmsg or "签到已过期，请重新扫码")
                return await self._failed_sign_result(course_sched_id, date_str)
            stu_status = parse_int((body.get("result") or {}).get("stuSignStatus"))
            if stu_status == 1:
                return ClassroomSignResult(
                    success=True, already_signed=False, message="课堂签到成功"
                )
            if stu_status == 0:
                return await self._failed_sign_result(course_sched_id, date_str)
            return await self._unknown_sign_outcome(
                course_sched_id, date_str, "课堂签到响应缺少 stuSignStatus，结果待确认"
            )
