scores = [("ada", [3, 7, 9]), ("bob", [5, 2]), ("cy", [8])]
latest = {name: xs[-1] for name, xs in scores}
for name, x in latest.items():
    print(f"{name} {x}")
print(latest["bob"], scores[-1][0])
