from dataclasses import dataclass

from safety import typed


@typed
@dataclass(frozen=True)
class User:
    name: str
    email: str
    active: bool


@typed
def active_emails(users: list[User]) -> list[str]:
    return [u.email.lower() for u in users if u.active]


users = [
    User("Ada", "ADA@Example.com", True),
    User("Bob", "bob@example.com", False),
    User("Cy", "Cy@Example.com", True),
]
for email in active_emails(users):
    print(email)
