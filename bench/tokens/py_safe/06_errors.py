from safety import typed


class ConfigError(Exception):
    pass


@typed
def parse_port(text: str) -> int:
    if text == "":
        raise ConfigError("missing port")
    if not text.isdigit():
        raise ConfigError(f"bad port: {text}")
    return int(text)


for t in ["8080", "", "80x"]:
    try:
        print(f"port {parse_port(t)}")
    except ConfigError as e:
        print(e)
