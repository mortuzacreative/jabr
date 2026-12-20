from collections import Counter

from safety import typed


@typed
def top_words(text: str, n: int) -> list[tuple[str, int]]:
    return Counter(text.lower().split()).most_common(n)


text = "the cat and the hat and the bat"
for word, count in top_words(text, 3):
    print(f"{word}: {count}")
