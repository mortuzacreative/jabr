from dataclasses import dataclass
from typing import assert_never

from safety import typed


@typed
@dataclass(frozen=True)
class Circle:
    r: float


@typed
@dataclass(frozen=True)
class Rect:
    w: float
    h: float


Shape = Circle | Rect


@typed
def area(s: Shape) -> float:
    match s:
        case Circle(r):
            return 3.14159 * r * r
        case Rect(w, h):
            return w * h
        case _:
            assert_never(s)


shapes = [Circle(1.0), Rect(2.0, 3.0)]
print(sum(area(s) for s in shapes))
