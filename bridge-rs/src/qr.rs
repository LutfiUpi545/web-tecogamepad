/// Pure-Rust offline SVG QR Code generator (Byte Mode, EC Level L, Versions 1-6).

struct GfTables {
    exp: [u8; 512],
    log: [u8; 256],
}

fn build_gf() -> GfTables {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: usize = 1;
    for i in 0..255 {
        exp[i] = x as u8;
        log[x] = i as u8;
        x <<= 1;
        if (x & 0x100) != 0 {
            x ^= 0x11d;
        }
    }
    for i in 255..512 {
        exp[i] = exp[i - 255];
    }
    GfTables { exp, log }
}

fn gf_mul(gf: &GfTables, a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    gf.exp[(gf.log[a as usize] as usize) + (gf.log[b as usize] as usize)]
}

fn rs_encode(gf: &GfTables, data: &[u8], ec_count: usize) -> Vec<u8> {
    let mut gen = vec![1u8];
    for i in 0..ec_count {
        let mut next = vec![0u8; gen.len() + 1];
        let root = gf.exp[i];
        for (j, &c) in gen.iter().enumerate() {
            next[j] ^= c;
            next[j + 1] ^= gf_mul(gf, c, root);
        }
        gen = next;
    }
    let mut res = vec![0u8; data.len() + ec_count];
    res[..data.len()].copy_from_slice(data);
    for i in 0..data.len() {
        let coef = res[i];
        if coef != 0 {
            for (j, &g) in gen.iter().enumerate() {
                res[i + j] ^= gf_mul(gf, g, coef);
            }
        }
    }
    res[data.len()..].to_vec()
}

struct QrSpec {
    size: usize,
    data_cw: usize,
    ec_per_block: usize,
    blocks: usize,
    align: &'static [usize],
}

const SPECS: &[QrSpec] = &[
    QrSpec { size: 0, data_cw: 0, ec_per_block: 0, blocks: 0, align: &[] },
    QrSpec { size: 21, data_cw: 19, ec_per_block: 7, blocks: 1, align: &[] },
    QrSpec { size: 25, data_cw: 34, ec_per_block: 10, blocks: 1, align: &[6, 18] },
    QrSpec { size: 29, data_cw: 55, ec_per_block: 15, blocks: 1, align: &[6, 22] },
    QrSpec { size: 33, data_cw: 80, ec_per_block: 20, blocks: 1, align: &[6, 26] },
    QrSpec { size: 37, data_cw: 108, ec_per_block: 26, blocks: 1, align: &[6, 30] },
    QrSpec { size: 41, data_cw: 136, ec_per_block: 18, blocks: 2, align: &[6, 34] },
];

const FORMAT_BITS_L: [u16; 8] = [
    0x77c4, 0x72f3, 0x7daa, 0x789d, 0x662f, 0x6318, 0x6c41, 0x6976,
];

pub fn generate_qr_svg(text: &str) -> Result<String, &'static str> {
    let raw = text.as_bytes();
    let ver = (1..SPECS.len())
        .find(|&v| raw.len() <= SPECS[v].data_cw - 2)
        .ok_or("URL too long for offline QR generator")?;

    let spec = &SPECS[ver];
    let mut bits = Vec::with_capacity(spec.data_cw * 8);
    let mut push_bits = |val: usize, count: usize| {
        for i in (0..count).rev() {
            bits.push(((val >> i) & 1) as u8);
        }
    };
    push_bits(0x4, 4);
    push_bits(raw.len(), 8);
    for &b in raw {
        push_bits(b as usize, 8);
    }
    let max_bits = spec.data_cw * 8;
    for _ in 0..4 {
        if bits.len() < max_bits {
            bits.push(0);
        }
    }
    while bits.len() % 8 != 0 {
        bits.push(0);
    }

    let mut data_cw = vec![0u8; spec.data_cw];
    let mut idx = 0;
    for chunk in bits.chunks_exact(8) {
        let mut v = 0u8;
        for &b in chunk {
            v = (v << 1) | b;
        }
        data_cw[idx] = v;
        idx += 1;
    }
    let pads = [0xec, 0x11];
    let mut p = 0;
    while idx < spec.data_cw {
        data_cw[idx] = pads[p & 1];
        idx += 1;
        p += 1;
    }

    let gf = build_gf();
    let block_size = spec.data_cw / spec.blocks;
    let mut d_blocks = Vec::with_capacity(spec.blocks);
    let mut e_blocks = Vec::with_capacity(spec.blocks);
    for b in 0..spec.blocks {
        let slice = &data_cw[b * block_size..(b + 1) * block_size];
        d_blocks.push(slice.to_vec());
        e_blocks.push(rs_encode(&gf, slice, spec.ec_per_block));
    }

    let mut codewords = Vec::with_capacity(spec.data_cw + spec.ec_per_block * spec.blocks);
    for i in 0..block_size {
        for b in &d_blocks {
            codewords.push(b[i]);
        }
    }
    for i in 0..spec.ec_per_block {
        for e in &e_blocks {
            codewords.push(e[i]);
        }
    }

    let size = spec.size;
    let mut modules = vec![vec![0u8; size]; size];
    let mut reserved = vec![vec![false; size]; size];

    let set_mod = |modules: &mut Vec<Vec<u8>>, reserved: &mut Vec<Vec<bool>>, r: isize, c: isize, val: bool| {
        if r >= 0 && (r as usize) < size && c >= 0 && (c as usize) < size {
            modules[r as usize][c as usize] = if val { 1 } else { 0 };
            reserved[r as usize][c as usize] = true;
        }
    };

    let draw_finder = |modules: &mut Vec<Vec<u8>>, reserved: &mut Vec<Vec<bool>>, top: isize, left: isize| {
        for r in -1..=7 {
            for c in -1..=7 {
                let in_outer = (0..=6).contains(&r) && (0..=6).contains(&c);
                let border = r == 0 || r == 6 || c == 0 || c == 6;
                let center = (2..=4).contains(&r) && (2..=4).contains(&c);
                set_mod(modules, reserved, top + r, left + c, in_outer && (border || center));
            }
        }
    };
    draw_finder(&mut modules, &mut reserved, 0, 0);
    draw_finder(&mut modules, &mut reserved, 0, (size - 7) as isize);
    draw_finder(&mut modules, &mut reserved, (size - 7) as isize, 0);

    for i in 8..(size - 8) {
        set_mod(&mut modules, &mut reserved, 6, i as isize, i % 2 == 0);
        set_mod(&mut modules, &mut reserved, i as isize, 6, i % 2 == 0);
    }

    for &r in spec.align {
        for &c in spec.align {
            if reserved[r][c] {
                continue;
            }
            for dr in -2isize..=2 {
                for dc in -2isize..=2 {
                    let d = dr.abs().max(dc.abs());
                    set_mod(&mut modules, &mut reserved, r as isize + dr, c as isize + dc, d == 2 || d == 0);
                }
            }
        }
    }

    set_mod(&mut modules, &mut reserved, (4 * ver + 9) as isize, 8, true);
    for i in 0..9 {
        if i != 6 {
            reserved[8][i] = true;
            reserved[i][8] = true;
        }
    }
    for i in 0..8 {
        reserved[8][size - 1 - i] = true;
        reserved[size - 1 - i][8] = true;
    }

    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut upward = true;
    let mut col = (size - 1) as isize;
    while col > 0 {
        if col == 6 {
            col -= 1;
        }
        for i in 0..size {
            let row = if upward { size - 1 - i } else { i };
            for dx in 0..2 {
                let c = (col - dx) as usize;
                if reserved[row][c] {
                    continue;
                }
                let bit = if bit_idx < total_bits {
                    let b = (codewords[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1;
                    bit_idx += 1;
                    b
                } else {
                    0
                };
                modules[row][c] = bit;
            }
        }
        upward = !upward;
        col -= 2;
    }

    let coords1: [(usize, usize); 15] = [
        (8, 0), (8, 1), (8, 2), (8, 3), (8, 4), (8, 5), (8, 7), (8, 8),
        (7, 8), (5, 8), (4, 8), (3, 8), (2, 8), (1, 8), (0, 8),
    ];

    let mut best_grid = Vec::new();
    let mut best_score = usize::MAX;

    for m in 0..8 {
        let mut grid = modules.clone();
        for r in 0..size {
            for c in 0..size {
                if !reserved[r][c] {
                    let flip = match m {
                        0 => (r + c) % 2 == 0,
                        1 => r % 2 == 0,
                        2 => c % 3 == 0,
                        3 => (r + c) % 3 == 0,
                        4 => ((r / 2) + (c / 3)) % 2 == 0,
                        5 => (r * c) % 2 + (r * c) % 3 == 0,
                        6 => ((r * c) % 2 + (r * c) % 3) % 2 == 0,
                        _ => ((r + c) % 2 + (r * c) % 3) % 2 == 0,
                    };
                    if flip {
                        grid[r][c] ^= 1;
                    }
                }
            }
        }

        let fmt = FORMAT_BITS_L[m];
        for (i, &(r, c)) in coords1.iter().enumerate() {
            grid[r][c] = ((fmt >> (14 - i)) & 1) as u8;
        }
        for i in 0..7 {
            grid[size - 1 - i][8] = ((fmt >> i) & 1) as u8;
        }
        for i in 0..8 {
            grid[8][size - 8 + i] = ((fmt >> (7 + i)) & 1) as u8;
        }

        let mut score = 0usize;
        for r in 0..size {
            let mut run = 1;
            for c in 1..size {
                if grid[r][c] == grid[r][c - 1] {
                    run += 1;
                } else {
                    if run >= 5 {
                        score += 3 + (run - 5);
                    }
                    run = 1;
                }
            }
            if run >= 5 {
                score += 3 + (run - 5);
            }
        }
        for c in 0..size {
            let mut run = 1;
            for r in 1..size {
                if grid[r][c] == grid[r - 1][c] {
                    run += 1;
                } else {
                    if run >= 5 {
                        score += 3 + (run - 5);
                    }
                    run = 1;
                }
            }
            if run >= 5 {
                score += 3 + (run - 5);
            }
        }
        for r in 0..(size - 1) {
            for c in 0..(size - 1) {
                let v = grid[r][c];
                if v == grid[r][c + 1] && v == grid[r + 1][c] && v == grid[r + 1][c + 1] {
                    score += 3;
                }
            }
        }
        if score < best_score {
            best_score = score;
            best_grid = grid;
        }
    }

    let qz = 3;
    let total = size + qz * 2;
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {total} {total}" shape-rendering="crispEdges"><rect width="{total}" height="{total}" fill="#FFFFFF"/><path fill="#111111" d=""##
    );
    for (r, row) in best_grid.iter().enumerate() {
        for (c, &cell) in row.iter().enumerate() {
            if cell == 1 {
                svg.push_str(&format!("M{},{}h1v1h-1z", c + qz, r + qz));
            }
        }
    }
    svg.push_str(r##""/></svg>"##);
    Ok(svg)
}
