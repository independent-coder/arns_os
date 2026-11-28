use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use spin::Mutex;

static FS: Mutex<BTreeMap<String, Vec<u8>>> = Mutex::new(BTreeMap::new());

pub fn init() {
    let mut fs = FS.lock();
    fs.insert(
        "readme.txt".to_string(),
        b"Welcome to ArnsOS RAM filesystem!\nCommands: ls, cat, write, append, touch, rm, edit, run\nTry: run demo.as  or  cat script_doc.txt\n".to_vec(),
    );
    fs.insert(
        "demo.as".to_string(),
        b"# ArnsScript Demo!\nlet name = \"ArnsOS\"\nprint \"Hello from \" name \"!\"\n\nlet sum = 0\nfor i = 1 to 10\n    let sum = sum + i\nend\nprint \"Sum 1..10 = \" sum\n\nif sum == 55\n    print \"Math works! Playing chime...\"\n    beep 523 80\n    sleep 6\n    beep 659 80\n    sleep 6\n    beep 784 120\nend\n".to_vec(),
    );
    fs.insert(
        "tax.as".to_string(),
        b"input qty \"Qty: \"\n\
input price \"Price: \"\n\n\
let sousTotal = qty * price\n\
print \"Sous-Total est: \" sousTotal \"!\"\n\
sleep 60\n\n\
input taux \"Taux de Taxes (Decimal): \"\n\n\
let total = sousTotal + (sousTotal * taux)\n\
print \"Total est de: \" total \"!\"\n\n\
print \"Math Check 1: \" qty \"*\" price \" = \" sousTotal\n\
print \"Math Check 2: \" sousTotal \"+\" \"(\" sousTotal \"*\" taux \")\" \" = \" total \"!\"\n".to_vec(),
    );
    fs.insert(
        "script_doc.txt".to_string(),
        b"=== ArnsScript Reference (run <file.as>) ===\n\n\
# Comments start with #\n\n\
1. Variables (i64 & String):\n\
   let x = 42\n\
   let msg = \"Hello\"\n\
   let x = x * 2 + 1\n\n\
2. Printing:\n\
   print \"Value is: \" x\n\n\
3. Conditions (== != < <= > >=):\n\
   if x > 10\n\
       print \"Big!\"\n\
   else\n\
       print \"Small\"\n\
   end\n\n\
4. Loops:\n\
   for i = 1 to 5\n\
       print \"i = \" i\n\
   end\n\n\
   while x > 0\n\
       let x = x - 1\n\
   end\n\n\
5. Functions & Escapes:\n\
   fn chime\n\
       beep 660 80\n\
   end\n\
   call chime\n\
   print \"Line 1\\nLine 2\"\n\n\
6. Builtins:\n\
   rand(1, 100)       - Random integer in [min..=max] (or rand(n) in 0..n)\n\
   input x \"Prompt: \" - Read user input (number or string)\n\
   beep <hz> <ms>     - Play PC speaker tone\n\
   sleep <ticks>      - Pause (60 ticks = 1 sec)\n\
   clear              - Clear screen\n".to_vec(),
    );
}

pub fn list() -> Vec<(String, usize)> {
    let fs = FS.lock();
    fs.iter().map(|(k, v)| (k.clone(), v.len())).collect()
}

pub fn read(name: &str) -> Option<Vec<u8>> {
    let fs = FS.lock();
    fs.get(name).cloned()
}

pub fn write(name: &str, data: &[u8]) {
    let mut fs = FS.lock();
    fs.insert(name.to_string(), data.to_vec());
}

pub fn append(name: &str, data: &[u8]) {
    let mut fs = FS.lock();
    let entry = fs.entry(name.to_string()).or_default();
    if !entry.is_empty() && !entry.ends_with(b"\n") {
        entry.push(b'\n');
    }
    entry.extend_from_slice(data);
}

pub fn touch(name: &str) {
    let mut fs = FS.lock();
    fs.entry(name.to_string()).or_default();
}

pub fn remove(name: &str) -> bool {
    let mut fs = FS.lock();
    fs.remove(name).is_some()
}
