# Modules

Split a program over several files. Each file is a module.

## Using another file

Put this in `shop.jabr`:

```jabr only file=shop.jabr
pub type Price = float where it >= 0.0
pub type Item = {name: str, price: Price}

pub fn total(items: [Item]) -> float = items | map with_tax | sum

pub fn describe(i: Item) -> str = "{i.name} at {i.price}"

fn with_tax(i: Item) -> float = i.price * 1.25
```

Then use it from a file in the same folder:

```jabr
use shop

let cart = [shop.Item("pen", 2.0), shop.Item("pad", 6.0)]
print(shop.total(cart))
print(cart | map shop.describe)
```

`use shop` loads `shop.jabr`, and its items are reached as `shop.name`.

## pub

Only items marked `pub` can be used from outside. Everything else is private to the file, so you can change it freely:

```jabr error E0608
use shop

print(shop.with_tax(shop.Item("pen", 2.0)))
```

## Importing names

List names in parentheses to use them without the prefix:

```jabr
use shop (Item, total)

print(total([Item("ink", 4.0)]))
```

For a sum type, importing the type brings its variants with it.

## Folders

`use app.models` loads `models.jabr` in the folder `app`, starting from the folder of the file with the `use`:

```jabr only file=app/models.jabr
pub type Role = Admin | Guest(name: str)
```

```jabr
use app.models (Role)

fn hello(r: Role) -> str =
  match r
    Admin -> "welcome back"
    Guest(name) -> "hello, {name}"

print(hello(Admin), hello(Guest("Ada")))
```

If the first part of the path is a dependency in your `jabr.toml`, it's loaded from that [package](packages.md) instead.

## Good to know

- Modules can use other modules, but not in a circle ([E0609](error-codes.md#e0609-circular-import)).
- A module's top-level code runs once, when it's first used.
- A program and all its modules are compiled into one `.exe` or `.wasm`, so those files are all you need to share.
- Contracts and types with rules keep working across files.
