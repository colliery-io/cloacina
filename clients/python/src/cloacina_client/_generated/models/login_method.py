from enum import StrEnum


class LoginMethod(StrEnum):
    KEY = "key"
    PASSWORD = "password"
    SSO = "sso"

    def __str__(self) -> str:
        return str(self.value)
