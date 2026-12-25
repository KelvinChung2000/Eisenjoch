"""Log lines of the command lines on stderr."""

import sys
from typing import TYPE_CHECKING

from loguru import logger

if TYPE_CHECKING:
    from loguru import Message


def _write(message: Message) -> None:
    sys.stderr.write(message)


def log_to_stderr() -> None:
    logger.remove()
    logger.add(_write, level="INFO", format="{level}: {message}")
