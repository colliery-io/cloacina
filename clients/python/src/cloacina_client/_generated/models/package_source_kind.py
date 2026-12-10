from enum import StrEnum


class PackageSourceKind(StrEnum):
    CARGO_REGISTRY = "cargo_registry"
    GIT_HTTPS = "git_https"
    GIT_SSH = "git_ssh"
    PYTHON_INDEX = "python_index"

    def __str__(self) -> str:
        return str(self.value)
