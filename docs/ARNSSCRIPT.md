# ArnsScript 3.0 Reference (`.as`)

**ArnsScript 3.0** is a full-featured interpreted scripting language built directly into **ArnsOS** (`kernel/src/script.rs`), with an optional **self-hosting native x86_64 AOT compiler** (`crates/arns_cc`, invoked via `compile myprog.as myprog.elf` — supporting `let`, arrays `arr[i]`, `if`/`else`, `while`, `for`, recursive `fn`, and Ring 3 syscalls — to produce standalone Ring 3 ELF64 executables).
You can run scripts from the shell (`run myprog.as [args...]`), compile them to native x86_64 (`compile myprog.as [out.elf]` + `exec out.elf`), execute one-liners (`run -e "print 2 ** 10"`), code interactively in the **REPL** (`arns` or `script`), or develop inside **ArnsEdit 2.0** (`edit myprog.as`, press **`F5`** to Save & Run).

Scripts work seamlessly on both **ArnsFS** and **FAT32 / USB** (`/fat/...`), and console loops can be aborted cleanly at any time with **`Esc`**.

---

## 1. Comments, Types & Variables

Comments start with `#` or `//`. Variables are dynamically typed and support:
- **`num`** — 64-bit floating point (`42`, `3.14`, hex `0xFF`)
- **`str`** — UTF-8 strings (`"hello"`, `'world'`, escapes `\n`, `\r`, `\t`, `\"`, `\'`, `\\`, and **`${expr}` string interpolation**!)
- **`bool`** — `true`, `false`
- **`list`** — heterogeneous dynamic arrays (`[1, "two", [3, 4]]`, negative indexing `arr[-1]`)
- **`map`** — key-value dictionaries (`{ name: "ArnsOS", cores: 4 }`, dot & bracket indexing `m.name`, `m["cores"]`)
- **`null`** — empty value

```text
# Declare with `let` or assign directly
let qty = 5
let price = 19.99
let name = "ArnsOS"
let active = true
let items = [10, 20, 30]
let cfg = { host: "example.com", port: 443 }

# String interpolation `${expr}`
print "Welcome to ${name} (${cfg.host}:${cfg.port}) — total: ${qty * price}"

# Reassign & compound operators (=, +=, -=, *=, /=, %=)
qty += 2
items[0] = 99
cfg.port = 8443
push items 40
pop items
```

---

## 2. Expressions & Operators

| Category | Operators |
| :--- | :--- |
| **Arithmetic** | `+`, `-`, `*`, `/`, `%`, `**` (power), unary `-` |
| **Strings & Lists** | `+` (concatenate strings or lists), `*` (repeat string: `"-" * 10`), `x[i]` (index) |
| **Comparisons** | `==`, `!=`, `<`, `<=`, `>`, `>=` (return `bool`) |
| **Logical** | `and` / `&&`, `or` / `||`, `not` / `!` |

---

## 3. Control Flow

### `if` / `elif` / `else` / `end`
```text
if total > 100
    print "VIP shipping!"
elif total > 50
    print "Free shipping!"
else
    print "Standard shipping"
end
```

### `for` loops (numeric with optional `step`, or `in` list/string)
```text
for i = 0 to 10 step 2
    print "i = " i
end

for fruit in ["apple", "pear", "plum"]
    print "- " fruit
end
```

### `while` / `break` / `continue` / `end`
```text
let n = 0
while true
    n += 1
    if n % 2 == 0
        continue
    end
    print n
    if n >= 9
        break
    end
end
```

### `try` / `catch` / `end` & `import`
```text
import "utils.as"

try
    let body = http_get("https://httpbin.org/json")
    let obj = json_parse(body)
    print "Loaded: ${obj.slideshow.title}"
catch err
    print "Caught error: ${err}"
end
```

---

## 4. Functions (Parameters, Local Scope, Recursion & `return`)

Functions accept parameters, have local scopes, support recursion (up to 64 levels deep), and can be called directly inside expressions (or via legacy `call name`):

```text
fn fib(n)
    if n <= 1
        return n
    end
    return fib(n - 1) + fib(n - 2)
end

print "fib(10) = " fib(10)
```

---

## 5. Standard Library Built-ins

### Math
`abs(x)`, `min(a, b)`, `max(a, b)`, `clamp(x, lo, hi)`, `floor(x)`, `ceil(x)`, `round(x)`, `sqrt(x)`, `sin(x)`, `cos(x)`, `tan(x)`, `atan2(y, x)`, `pow(a, b)`, `log(x)` / `ln(x)`, `exp(x)`, `pi()`, `rand(n)` / `rand(min, max)`

### Strings, Lists, Maps, JSON & Types
- **Strings & Lists:** `len(x)`, `upper(s)`, `lower(s)`, `trim(s)`, `contains(x, sub)`, `replace(s, from, to)`, `substr(s, start, count)`, `split(s, sep)`, `join(list, sep)`, `slice(x, start, end)`, `range(n)` / `range(a, b, step)`, `chr(code)`, `ord(str)`, `int(x)`, `num(x)`, `str(x)`, `bool(x)`, `type(x)`
- **Maps & JSON:** `keys(m)`, `values(m)`, `has_key(m, k)`, `del_key(m, k)`, `json_parse(str)`, `json_stringify(val)`
- **System, Crypto & Clipboard:** `date()`, `time()`, `cores()`, `ram_free()`, `clipboard()`, `set_clipboard(str)`, `sha256(str)`, `http_get(url)`, `dns(host)`

### Console, Audio & Timing
| Statement / Function | Description |
| :--- | :--- |
| `print ...` | Print expressions followed by a newline |
| `puts ...` / `print_inline ...` | Print expressions without a trailing newline |
| `color <fg> [bg]` / `color reset` | Change console text color (`light_cyan`, `light_green`, `yellow`, `light_red`, `white`, etc.) |
| `clear` | Clear the console screen |
| `table "H1\|H2", "a\|b", ...` | Render an HD ASCII box table |
| `input var ["prompt"]` | Read user input (auto-parsed as `num` or `str`) |
| `tone(hz, ms)` / `beep <hz> <ms>` | Play an audio tone |
| `sleep_ms(ms)` / `sleep <ticks>` | Pause execution (`60` ticks = 1 second) |
| `ticks()`, `ms()`, `uptime()` | Read PIT ticks, milliseconds, or uptime in seconds |
| `args()` | Return list of CLI arguments passed to `run script.as arg1 arg2` |

### OS, Shell & Filesystem (ArnsFS & `/fat/...`)
| Statement / Function | Description |
| :--- | :--- |
| `shell "cmd ..."` | Execute any ArnsOS shell command directly on the console (e.g. `shell "arnsmpeg -i a.png a.webp"`) |
| `exec("cmd ...")` | Run a shell command and capture its stdout as a `str` |
| `exists(path)` | Check if a file or directory exists |
| `read_file(path)` / `read var "file"` | Read a file's contents into a `str` |
| `write_file(path, text)` / `write "file" text` | Write text to a file |
| `append_file(path, text)` | Append text to a file |
| `ls(dir)` | Return a `list` of filenames in a directory |
| `mkdir(path)`, `rm(path)` | Create a directory or remove a file |

### Networking & Media
| Statement | Description |
| :--- | :--- |
| `dhcp` | Acquire IP, Gateway & DNS dynamically via DHCP |
| `dns <var> <host>` | Resolve a hostname via UDP DNS into `<var>` |
| `ping <ip\|host>` | Send ICMP Echo Requests |
| `fetch <var> <url>` | Perform an HTTP/HTTPS (TLS 1.3) GET request into `<var>` |
| `download <url> <file>` | Download an HTTP/HTTPS URL to ArnsFS or `/fat/...` |
| `download <url> > view` | Stream an HTTP/HTTPS image directly into RAM and open in **ArnsView HD** |
| `view <file\|url>` | Open a local image or URL in **ArnsView HD** |

---

## 6. HD 2D Graphics & Interactive Game API

Write full 60 FPS double-buffered HD graphical apps and games directly in `.as` scripts! The console automatically redraws cleanly when the script exits.

| Function | Description |
| :--- | :--- |
| `fb_w()`, `fb_h()` | Native HD framebuffer width & height in pixels |
| `gfx_clear(r, g, b)` | Clear the backbuffer to RGB color |
| `gfx_pixel(x, y, r, g, b)` | Plot a single pixel |
| `gfx_rect(x, y, w, h, r, g, b)` | Draw a filled rectangle |
| `gfx_rounded_rect(x, y, w, h, rad, r, g, b)` | Draw a filled rounded rectangle |
| `gfx_box(x, y, w, h, r, g, b)` | Draw a rectangle outline |
| `gfx_line(x0, y0, x1, y1, r, g, b)` | Draw a Bresenham line |
| `gfx_circle(cx, cy, rad, r, g, b)` | Draw a filled circle |
| `gfx_text(x, y, txt, r, g, b [, scale])` | Draw crisp 8×8 scaled bitmap text |
| `gfx_image(path, x, y, w, h)` | Decode & draw a PNG/JPEG/BMP/IAZ/WebP image onto the framebuffer |
| `gfx_cursor(x, y)` | Draw the native OS HD mouse cursor |
| `gfx_present()` | Blit the RAM backbuffer to VRAM (flicker-free) |
| `key()` | Non-blocking key read (`"esc"`, `"up"`, `"down"`, `"left"`, `"right"`, `"space"`, `"enter"`, `"a"`–`"z"`, `"0"`–`"9"`, or `""`) |
| `mouse_x()`, `mouse_y()`, `mouse_btn()` | Native HD mouse coordinates & button bitmask (bit 0=L, 1=R, 2=M) |

### Interactive Game Example (`run bounce.as`)
```text
let w = fb_w()
let h = fb_h()
let x = w / 2
let y = h / 2
let vx = 5
let vy = 4

while true
    if key() == "esc"
        break
    end
    let px = clamp(mouse_x() - 60, 0, w - 120)
    x += vx
    y += vy
    if x < 18 or x > w - 18
        vx = -vx
    end
    if y < 18 or (y > h - 54 and x >= px and x <= px + 120 and vy > 0)
        vy = -vy
    end
    gfx_clear(14, 18, 32)
    gfx_rect(px, h - 36, 120, 14, 80, 220, 140)
    gfx_circle(x, y, 18, 255, 180, 60)
    gfx_present()
    sleep_ms(16)
end
```

---

## 7. Interactive REPL & Mini-IDE Workflow

- **Interactive REPL**: type `arns` (or `script`) in the shell to launch `as> `. Supports persistent variables, expressions (`=> result`), and multi-line `if`/`for`/`while`/`fn` blocks. Type `exit` to return to the shell.
- **One-liner**: `run -e "print sqrt(144) + 2 ** 8"`
- **ArnsEdit 2.0**: open any `.as` file with `edit <file.as>` — **`F2`** Save, **`F5`** Save & Run, **`Esc`** Quit.

---

## 8. GDI / Raster Operations

Direct HD framebuffer raster primitives inspired by Windows GDI (`copy` / `srccopy`, `xor` / `srcinvert`, `and` / `srcand`, `or` / `srcpaint`, `not` / `notsrccopy`, `invert` / `dstinvert`):

```text
patblt 100 100 300 200 255 0 180 xor
bitblt 120 120 300 200 100 100 copy
stretchblt 40 40 1200 640 0 0 1280 720 xor
raster
```
