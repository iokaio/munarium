# SPDX-License-Identifier: Apache-2.0
"""Retry pacing: jittered exponential backoff (clock-nanos jitter — no
security requirement, just pacing)."""

from __future__ import annotations

import asyncio
import time


def backoff_seconds(attempt: int) -> float:
    """Jittered backoff for attempt n (1-based): base 2^(n-1) * 100ms, ±50%,
    clamped to [0.05s, 2s]."""
    base_ms = 100 * (1 << min(attempt - 1, 6))
    jitter = time.time_ns() % max(base_ms, 1)
    return min(max((base_ms / 2 + jitter) / 1000.0, 0.05), 2.0)


def _wait(attempt: int, delay: float | None, timeout: float | None) -> float | None:
    wait = max(backoff_seconds(attempt), delay or 0)
    return None if timeout is not None and wait > timeout else wait


def sleep_sync(attempt: int, delay: float | None = None, timeout: float | None = None) -> bool:
    wait = _wait(attempt, delay, timeout)
    if wait is None:
        return False
    time.sleep(wait)
    return True


async def sleep_async(
    attempt: int, delay: float | None = None, timeout: float | None = None
) -> bool:
    wait = _wait(attempt, delay, timeout)
    if wait is None:
        return False
    await asyncio.sleep(wait)
    return True
