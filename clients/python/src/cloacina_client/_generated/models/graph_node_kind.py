from enum import StrEnum


class GraphNodeKind(StrEnum):
    ACCUMULATOR = "accumulator"
    REACTOR = "reactor"

    def __str__(self) -> str:
        return str(self.value)
