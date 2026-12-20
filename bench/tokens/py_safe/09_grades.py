from collections import defaultdict

grades = [("ada", 90), ("bob", 70), ("ada", 80), ("bob", 60), ("cy", 100)]

by_name: dict[str, list[int]] = defaultdict(list)
for name, score in grades:
    by_name[name].append(score)

for name, scores in by_name.items():
    print(f"{name}: {sum(scores) / len(scores)}")
