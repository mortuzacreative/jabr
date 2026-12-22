from safety import typed


@typed
def run(cmd: list[str]) -> str:
    match cmd:
        case ["add", *words] if words:
            return f"added {' '.join(words)}"
        case ["done", n] if n.isdigit():
            return f"done {n}"
        case ["list"]:
            return "listing"
        case _:
            return "usage: add TEXT | done N | list"


for cmd in [["add", "buy", "milk"], ["done", "2"], ["done", "x"], ["list"], []]:
    print(run(cmd))
