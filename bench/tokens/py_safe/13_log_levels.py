from collections import Counter

from safety import typed


@typed
def level(line: str) -> str | None:
    match line.split():
        case [_, _, lvl, *_] if lvl in ("INFO", "WARN", "ERROR"):
            return lvl
        case _:
            return None


log = "09:00 web INFO started\n09:01 db ERROR timeout\nbad line\n09:02 db ERROR timeout\n09:03 web WARN slow"
levels = Counter(lvl for lvl in map(level, log.splitlines()) if lvl is not None)
for lvl, n in levels.items():
    print(f"{lvl}: {n}")
