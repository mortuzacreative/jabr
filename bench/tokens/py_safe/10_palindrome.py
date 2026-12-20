from safety import typed


@typed
def is_palindrome(s: str) -> bool:
    clean = "".join(c for c in s.lower() if c != " ")
    return clean == clean[::-1]


phrases = ["Never odd or even", "hello", "A man a plan a canal Panama"]
for p in phrases:
    print(f"{p}: {is_palindrome(p)}")
