package main

import (
	"errors"
	"fmt"
	"strings"
)

// Pure-Go offline QR Code generator (Byte Mode, EC Level L, Versions 1-6).

var gfExp [512]byte
var gfLog [256]byte

func init() {
	x := 1
	for i := 0; i < 255; i++ {
		gfExp[i] = byte(x)
		gfLog[x] = byte(i)
		x <<= 1
		if x&0x100 != 0 {
			x ^= 0x11d
		}
	}
	for i := 255; i < 512; i++ {
		gfExp[i] = gfExp[i-255]
	}
}

func gfMul(a, b byte) byte {
	if a == 0 || b == 0 {
		return 0
	}
	return gfExp[int(gfLog[a])+int(gfLog[b])]
}

func rsGenPoly(deg int) []byte {
	poly := []byte{1}
	for i := 0; i < deg; i++ {
		next := make([]byte, len(poly)+1)
		root := gfExp[i]
		for j, c := range poly {
			next[j] ^= c
			next[j+1] ^= gfMul(c, root)
		}
		poly = next
	}
	return poly
}

func rsEncode(data []byte, ecCount int) []byte {
	gen := rsGenPoly(ecCount)
	res := make([]byte, len(data)+ecCount)
	copy(res, data)
	for i := 0; i < len(data); i++ {
		coef := res[i]
		if coef != 0 {
			for j, g := range gen {
				res[i+j] ^= gfMul(g, coef)
			}
		}
	}
	return res[len(data):]
}

type qrSpec struct {
	size          int
	dataCodewords int
	ecPerBlock    int
	blocks        int
	align         []int
}

var qrSpecs = []qrSpec{
	{},
	{21, 19, 7, 1, nil},
	{25, 34, 10, 1, []int{6, 18}},
	{29, 55, 15, 1, []int{6, 22}},
	{33, 80, 20, 1, []int{6, 26}},
	{37, 108, 26, 1, []int{6, 30}},
	{41, 136, 18, 2, []int{6, 34}},
}

var formatBitsL = [8]uint16{
	0x77c4, 0x72f3, 0x7daa, 0x789d, 0x662f, 0x6318, 0x6c41, 0x6976,
}

func generateQRSvg(text string) (string, error) {
	raw := []byte(text)
	ver := 0
	for v := 1; v < len(qrSpecs); v++ {
		if len(raw) <= qrSpecs[v].dataCodewords-2 {
			ver = v
			break
		}
	}
	if ver == 0 {
		return "", errors.New("URL too long for offline QR generator")
	}

	spec := qrSpecs[ver]
	var bits []byte
	pushBits := func(val, count int) {
		for i := count - 1; i >= 0; i-- {
			bits = append(bits, byte((val>>i)&1))
		}
	}
	pushBits(0x4, 4)
	pushBits(len(raw), 8)
	for _, b := range raw {
		pushBits(int(b), 8)
	}
	maxBits := spec.dataCodewords * 8
	for i := 0; i < 4 && len(bits) < maxBits; i++ {
		bits = append(bits, 0)
	}
	for len(bits)%8 != 0 {
		bits = append(bits, 0)
	}
	dataCW := make([]byte, spec.dataCodewords)
	idx := 0
	for i := 0; i < len(bits); i += 8 {
		var v byte
		for j := 0; j < 8; j++ {
			v = (v << 1) | bits[i+j]
		}
		dataCW[idx] = v
		idx++
	}
	pads := [2]byte{0xec, 0x11}
	for p := 0; idx < spec.dataCodewords; p++ {
		dataCW[idx] = pads[p&1]
		idx++
	}

	blockSize := spec.dataCodewords / spec.blocks
	dBlocks := make([][]byte, spec.blocks)
	eBlocks := make([][]byte, spec.blocks)
	for b := 0; b < spec.blocks; b++ {
		dBlocks[b] = dataCW[b*blockSize : (b+1)*blockSize]
		eBlocks[b] = rsEncode(dBlocks[b], spec.ecPerBlock)
	}
	var codewords []byte
	for i := 0; i < blockSize; i++ {
		for b := 0; b < spec.blocks; b++ {
			codewords = append(codewords, dBlocks[b][i])
		}
	}
	for i := 0; i < spec.ecPerBlock; i++ {
		for b := 0; b < spec.blocks; b++ {
			codewords = append(codewords, eBlocks[b][i])
		}
	}

	size := spec.size
	modules := make([][]byte, size)
	reserved := make([][]bool, size)
	for i := 0; i < size; i++ {
		modules[i] = make([]byte, size)
		reserved[i] = make([]bool, size)
	}
	setMod := func(r, c int, val bool) {
		if r >= 0 && r < size && c >= 0 && c < size {
			if val {
				modules[r][c] = 1
			} else {
				modules[r][c] = 0
			}
			reserved[r][c] = true
		}
	}
	drawFinder := func(top, left int) {
		for r := -1; r <= 7; r++ {
			for c := -1; c <= 7; c++ {
				inOuter := r >= 0 && r <= 6 && c >= 0 && c <= 6
				border := r == 0 || r == 6 || c == 0 || c == 6
				center := r >= 2 && r <= 4 && c >= 2 && c <= 4
				setMod(top+r, left+c, inOuter && (border || center))
			}
		}
	}
	drawFinder(0, 0)
	drawFinder(0, size-7)
	drawFinder(size-7, 0)

	for i := 8; i < size-8; i++ {
		setMod(6, i, i%2 == 0)
		setMod(i, 6, i%2 == 0)
	}
	for _, r := range spec.align {
		for _, c := range spec.align {
			if reserved[r][c] {
				continue
			}
			for dr := -2; dr <= 2; dr++ {
				for dc := -2; dc <= 2; dc++ {
					ar, ac := dr, dc
					if ar < 0 {
						ar = -ar
					}
					if ac < 0 {
						ac = -ac
					}
					d := ar
					if ac > d {
						d = ac
					}
					setMod(r+dr, c+dc, d == 2 || d == 0)
				}
			}
		}
	}
	setMod(4*ver+9, 8, true)
	for i := 0; i < 9; i++ {
		if i != 6 {
			reserved[8][i] = true
			reserved[i][8] = true
		}
	}
	for i := 0; i < 8; i++ {
		reserved[8][size-1-i] = true
		reserved[size-1-i][8] = true
	}

	bitIdx := 0
	totalBits := len(codewords) * 8
	upward := true
	for col := size - 1; col > 0; col -= 2 {
		if col == 6 {
			col--
		}
		for i := 0; i < size; i++ {
			row := i
			if upward {
				row = size - 1 - i
			}
			for dx := 0; dx < 2; dx++ {
				c := col - dx
				if reserved[row][c] {
					continue
				}
				var bit byte
				if bitIdx < totalBits {
					bit = (codewords[bitIdx>>3] >> (7 - (bitIdx & 7))) & 1
					bitIdx++
				}
				modules[row][c] = bit
			}
		}
		upward = !upward
	}

	maskFns := []func(r, c int) bool{
		func(r, c int) bool { return (r+c)%2 == 0 },
		func(r, _ int) bool { return r%2 == 0 },
		func(_, c int) bool { return c%3 == 0 },
		func(r, c int) bool { return (r+c)%3 == 0 },
		func(r, c int) bool { return ((r/2)+(c/3))%2 == 0 },
		func(r, c int) bool { return (r*c)%2+(r*c)%3 == 0 },
		func(r, c int) bool { return ((r*c)%2+(r*c)%3)%2 == 0 },
		func(r, c int) bool { return ((r+c)%2+(r*c)%3)%2 == 0 },
	}

	var bestGrid [][]byte
	bestScore := 1 << 30
	coords1 := [15][2]int{
		{8, 0}, {8, 1}, {8, 2}, {8, 3}, {8, 4}, {8, 5}, {8, 7}, {8, 8},
		{7, 8}, {5, 8}, {4, 8}, {3, 8}, {2, 8}, {1, 8}, {0, 8},
	}

	for m, fn := range maskFns {
		grid := make([][]byte, size)
		for r := 0; r < size; r++ {
			grid[r] = make([]byte, size)
			copy(grid[r], modules[r])
			for c := 0; c < size; c++ {
				if !reserved[r][c] && fn(r, c) {
					grid[r][c] ^= 1
				}
			}
		}
		fmtBits := formatBitsL[m]
		for i := 0; i < 15; i++ {
			grid[coords1[i][0]][coords1[i][1]] = byte((fmtBits >> (14 - i)) & 1)
		}
		for i := 0; i < 7; i++ {
			grid[size-1-i][8] = byte((fmtBits >> i) & 1)
		}
		for i := 0; i < 8; i++ {
			grid[8][size-8+i] = byte((fmtBits >> (7 + i)) & 1)
		}

		score := 0
		for r := 0; r < size; r++ {
			run := 1
			for c := 1; c < size; c++ {
				if grid[r][c] == grid[r][c-1] {
					run++
				} else {
					if run >= 5 {
						score += 3 + (run - 5)
					}
					run = 1
				}
			}
			if run >= 5 {
				score += 3 + (run - 5)
			}
		}
		for c := 0; c < size; c++ {
			run := 1
			for r := 1; r < size; r++ {
				if grid[r][c] == grid[r-1][c] {
					run++
				} else {
					if run >= 5 {
						score += 3 + (run - 5)
					}
					run = 1
				}
			}
			if run >= 5 {
				score += 3 + (run - 5)
			}
		}
		for r := 0; r < size-1; r++ {
			for c := 0; c < size-1; c++ {
				v := grid[r][c]
				if v == grid[r][c+1] && v == grid[r+1][c] && v == grid[r+1][c+1] {
					score += 3
				}
			}
		}
		if score < bestScore {
			bestScore = score
			bestGrid = grid
		}
	}

	const qz = 3
	total := size + qz*2
	var sb strings.Builder
	fmt.Fprintf(&sb, `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 %d %d" shape-rendering="crispEdges"><rect width="%d" height="%d" fill="#FFFFFF"/><path fill="#111111" d="`, total, total, total, total)
	for r := 0; r < size; r++ {
		for c := 0; c < size; c++ {
			if bestGrid[r][c] == 1 {
				fmt.Fprintf(&sb, "M%d,%dh1v1h-1z", c+qz, r+qz)
			}
		}
	}
	sb.WriteString(`"/></svg>`)
	return sb.String(), nil
}
