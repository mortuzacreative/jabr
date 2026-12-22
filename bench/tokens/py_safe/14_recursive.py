from safety import typed


@typed
def total(xs: list[int]) -> int:
    match xs:
        case []:
            return 0
        case [x, *rest]:
            return x + total(rest)


@typed
def pairs(xs: list[int]) -> list[tuple[int, int]]:
    match xs:
        case [a, b, *rest]:
            return [(a, b)] + pairs(rest)
        case _:
            return []


print(total([1, 2, 3, 4]), pairs([1, 2, 3, 4, 5]))
