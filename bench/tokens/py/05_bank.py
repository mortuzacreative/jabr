from dataclasses import dataclass, replace


@dataclass(frozen=True)
class Account:
    owner: str
    balance: int


def withdraw(acct: Account, amt: int) -> Account:
    if amt <= 0:
        raise ValueError("amount must be positive")
    if amt > acct.balance:
        raise ValueError("insufficient funds")
    result = replace(acct, balance=acct.balance - amt)
    assert result.balance == acct.balance - amt
    return result


a = withdraw(Account("ada", 100), 30)
print(f"{a.owner} has {a.balance}")
