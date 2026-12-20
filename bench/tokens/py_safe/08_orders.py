from dataclasses import dataclass

from safety import typed


@typed
@dataclass(frozen=True)
class Item:
    name: str
    price: float
    qty: int


@typed
@dataclass(frozen=True)
class Order:
    id: int
    items: list[Item]
    paid: bool


@typed
def total(o: Order) -> float:
    return sum(i.price * i.qty for i in o.items)


@typed
def unpaid_totals(orders: list[Order]) -> list[tuple[int, float]]:
    return sorted(((o.id, total(o)) for o in orders if not o.paid), key=lambda t: t[1])


orders = [
    Order(1, [Item("pen", 2.0, 3), Item("pad", 5.0, 1)], False),
    Order(2, [Item("ink", 9.5, 2)], True),
    Order(3, [Item("cap", 1.25, 4)], False),
]
for id, amount in unpaid_totals(orders):
    print(f"order {id}: {amount}")
