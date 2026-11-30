# ArnsScript Reference (`.as`)

**ArnsScript** is a lightweight interpreted scripting language built directly into **ArnsOS** (`kernel/src/script.rs`).  
You can write scripts in **ArnsEdit** (`edit myprog.as`) with full syntax highlighting and run them instantly with **`F5`** (Save & Run) or from the shell with **`run myprog.as`**.

---

## 1. Comments & Variables

Comments start with `#`. Variables hold either **numbers (`f64`, integers & decimals)** or **strings (`String`)**.

```text
# This is a comment
let qty = 5
let price = 19.99
let name = "ArnsOS"
let total = qty * price
```

## 2. Expressions & Operators

- **Arithmetic**: `+`, `-`, `*`, `/`, `%`, unary `-`, parentheses `(...)`
- **String concatenation**: `+` joins strings and numbers (`"Total: " + total`)
- **Comparisons** (return `1` for true, `0` for false): `==`, `!=`, `<`, `<=`, `>`, `>=`

## 3. Output & String Escapes

`print` outputs any sequence of strings and expressions:

```text
print "Hello " name "!\nTotal = " total
```

Supported escape sequences inside `"..."`:
- `\n` — newline
- `\t` — tab (4 spaces)
- `\"` — literal quote
- `\\` — literal backslash

## 4. Interactive Input

`input <var> ["prompt"]` reads a line from the keyboard. If the input is a valid number (integer or decimal), it is stored as a number; otherwise as a string.

```text
input name "Your name: "
input rate "Tax rate (e.g. 0.15): "
```

## 5. Control Flow

### `if` / `else` / `end`
```text
if total > 50
    print "Free shipping!"
else
    print "Shipping: $5"
end
```

### `for` / `to` / `end`
```text
for i = 1 to 10
    print "i = " i
end
```

### `while` / `end`
```text
let n = 5
while n > 0
    print n
    let n = n - 1
end
```

## 6. Functions (`fn` / `call`)

Define reusable blocks with `fn <name>` ... `end` and invoke them with `call <name>`:

```text
fn fanfare
    beep 523 80
    sleep 6
    beep 659 80
    sleep 6
    beep 784 120
end

call fanfare
```

## 7. Built-in Functions & Commands

| Builtin | Description |
| :--- | :--- |
| `rand(min, max)` | Random integer in `[min..=max]` (seeded from `RDTSC` + `ticks`) |
| `rand(n)` | Random integer in `[0..n-1]` |
| `print ...` | Print expressions/strings followed by a newline |
| `input var ["prompt"]` | Read user input into `var` |
| `beep <hz> <ms>` | Play a PC Speaker tone |
| `sleep <ticks>` | Pause execution (`60` ticks = 1 second) |
| `clear` | Clear the console screen |
| `dhcp` | Acquire IP, Gateway & DNS dynamically via DHCP |
| `dns <var> <host>` | Resolve a hostname via UDP DNS into `<var>` |
| `ping <ip\|host>` | Send ICMP Echo Requests |
| `fetch <var> <url>` | Perform an HTTP/HTTPS (TLS 1.3) GET request into `<var>` |
| `download <url> <file>` | Download an HTTP/HTTPS URL directly into `ArnsFS` |
| `download <url> > view` | Stream an HTTP/HTTPS image directly into RAM and open in **ArnsView HD** (zero disk write!) |
| `read <var> <file>` | Read a file from `ArnsFS` into `<var>` |
| `write <file> <text>` | Write a string/number to a file in `ArnsFS` |
| `view <file\|url>` | Open a local image or HTTP/HTTPS URL (`PNG`/`JPEG`/`BMP`/`IAZ`/`PPM`) in **ArnsView HD** |

### Networking & Media Example
```text
dns ip "github.com"
print "github.com = " ip

download "https://img119.imagetwist.com/th/68662/y0li223o5alz.jpg" "pic.jpg"
view "pic.jpg"
```

---

## 8. Mini-IDE Workflow in ArnsEdit

Open any `.as` file with `edit <file.as>`:
- **Syntax highlighting**: keywords (cyan), strings (yellow), `\n` escapes (light red), numbers (pink), `#` comments (green)
- **`F2`**: Save to `ramfs`
- **`F5`**: Save & Run immediately, then press any key to return to the editor
- **`Esc`**: Quit (prompts confirmation if there are unsaved changes)

## GDI / Raster Operations (v0.6.1)
Direct HD framebuffer raster primitives inspired by Windows GDI (`copy` / `srccopy`, `xor` / `srcinvert`, `and` / `srcand`, `or` / `srcpaint`, `not` / `notsrccopy`, `invert` / `dstinvert`):

```arnsscript
patblt 100 100 300 200 255 0 180 xor
bitblt 120 120 300 200 100 100 copy
stretchblt 40 40 1200 640 0 0 1280 720 xor
raster
```
