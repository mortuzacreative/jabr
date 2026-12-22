import json

from safety import typed


@typed
def port_of(text: str) -> str:
    try:
        j = json.loads(text)
    except json.JSONDecodeError as e:
        return f"bad json at {e.pos}"
    p = j.get("port")
    if p is None:
        return "no port"
    if isinstance(p, bool) or not isinstance(p, (int, float)):
        return "port must be a number"
    return f"port {int(p)}"


for t in ['{"port": 8080}', '{"host": "x"}', '{"port": "80"}', '{port: 1}']:
    print(port_of(t))
