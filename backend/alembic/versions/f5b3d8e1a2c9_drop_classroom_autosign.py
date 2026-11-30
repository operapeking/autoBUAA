"""drop classroom auto-sign config keys

Revision ID: f5b3d8e1a2c9
Revises: d4f8a2c1b7e3
"""

from __future__ import annotations

import json

import sqlalchemy as sa
from alembic import op

revision = "f5b3d8e1a2c9"
down_revision = "d4f8a2c1b7e3"
branch_labels = None
depends_on = None

REMOVED_KEYS = ("auto_sign", "signin_offset_minutes")


def upgrade() -> None:
    conn = op.get_bind()
    row = conn.execute(
        sa.text("SELECT config_json FROM module_configs WHERE module = 'classroom'")
    ).fetchone()
    if row is None:
        return
    config = dict(json.loads(row[0]) if isinstance(row[0], str) else row[0] or {})
    for key in REMOVED_KEYS:
        config.pop(key, None)
    conn.execute(
        sa.text(
            "UPDATE module_configs SET config_json = :config WHERE module = 'classroom'"
        ),
        {"config": json.dumps(config, ensure_ascii=False)},
    )


def downgrade() -> None:
    pass
