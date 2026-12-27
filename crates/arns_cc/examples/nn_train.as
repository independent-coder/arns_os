// nn_train.as — Self-Hosting Native x86_64 Ring 3 Neural Network Trainer (2->2->1 MLP on XOR)
// Compile inside ArnsOS:  compile nn_train.as nn_train.elf
// Execute in Ring 3:      exec nn_train.elf
// Fixed-point Q10 arithmetic (1.0 = 1024), Leaky-ReLU + full Backpropagation + SGD!

fn lrelu(z) {
    if z > 0 { return z }
    return z / 8
}

fn dlrelu(z) {
    if z > 0 { return 1024 }
    return 128
}

println("=== ArnsCC Native x86_64 Ring 3 Neural Network Trainer (2->2->1 XOR MLP) ===")

// Initial asymmetric weights in Q10 (1.0 = 1024)
let w11 = 720
let w12 = 680
let b1  = -250
let w21 = 650
let w22 = 710
let b2  = -780
let v1  = 640
let v2  = -720
let bo  = 50

let lr = 96
let epoch = 0

// Clear a dark plot box on the HD framebuffer for live loss curve
fb_rect(20, 260, 420, 140, 0x101420)
fb_text(30, 268, "Native Ring 3 MLP Training Loss (XOR)", 0x7AA2F7)

while epoch < 400 {
    let total_loss = 0
    let sample = 0
    while sample < 4 {
        let x1 = 0
        let x2 = 0
        let target = 0
        if sample == 1 { x1 = 0; x2 = 1024; target = 1024 }
        if sample == 2 { x1 = 1024; x2 = 0; target = 1024 }
        if sample == 3 { x1 = 1024; x2 = 1024; target = 0 }

        // Forward pass
        let z1 = (w11 * x1 + w12 * x2) / 1024 + b1
        let h1 = lrelu(z1)
        let z2 = (w21 * x1 + w22 * x2) / 1024 + b2
        let h2 = lrelu(z2)
        let out = (v1 * h1 + v2 * h2) / 1024 + bo

        // Error & MSE accumulation
        let err = out - target
        let abs_e = err
        if abs_e < 0 { abs_e = -abs_e }
        total_loss = total_loss + abs_e

        // Backpropagation (output -> hidden)
        let dv1 = (err * h1) / 1024
        let dv2 = (err * h2) / 1024
        let dbo = err

        let dh1 = (err * v1) / 1024
        let dz1 = (dh1 * dlrelu(z1)) / 1024
        let dh2 = (err * v2) / 1024
        let dz2 = (dh2 * dlrelu(z2)) / 1024

        // SGD weight updates
        v1  = v1  - (dv1 * lr) / 1024
        v2  = v2  - (dv2 * lr) / 1024
        bo  = bo  - (dbo * lr) / 1024
        w11 = w11 - (((dz1 * x1) / 1024) * lr) / 1024
        w12 = w12 - (((dz1 * x2) / 1024) * lr) / 1024
        b1  = b1  - (dz1 * lr) / 1024
        w21 = w21 - (((dz2 * x1) / 1024) * lr) / 1024
        w22 = w22 - (((dz2 * x2) / 1024) * lr) / 1024
        b2  = b2  - (dz2 * lr) / 1024

        sample = sample + 1
    }

    // Plot loss bar on HD framebuffer
    let bar_h = total_loss / 32
    if bar_h > 105 { bar_h = 105 }
    if bar_h < 2 { bar_h = 2 }
    fb_rect(30 + epoch, 390 - bar_h, 1, bar_h, 0x9ECE6A)

    if epoch % 80 == 0 {
        println("Epoch ", epoch, " | L1 Loss (Q10): ", total_loss)
    }
    epoch = epoch + 1
}

println("Training complete! Testing XOR predictions (Q10: 0 ~ 0, 1024 ~ 1.0):")
let s = 0
while s < 4 {
    let x1 = 0
    let x2 = 0
    if s == 1 { x1 = 0; x2 = 1024 }
    if s == 2 { x1 = 1024; x2 = 0 }
    if s == 3 { x1 = 1024; x2 = 1024 }
    let h1 = lrelu((w11 * x1 + w12 * x2) / 1024 + b1)
    let h2 = lrelu((w21 * x1 + w22 * x2) / 1024 + b2)
    let out = (v1 * h1 + v2 * h2) / 1024 + bo
    println("  XOR(", x1 / 1024, ", ", x2 / 1024, ") -> ", out)
    s = s + 1
}
beep(880, 60)
exit(0)
