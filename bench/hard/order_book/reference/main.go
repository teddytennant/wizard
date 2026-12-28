// Command orderbook replays an exchange session: one command per line on
// stdin, one or more result lines per command on stdout.
package main

import (
	"bufio"
	"fmt"
	"os"
	"strconv"
	"strings"
)

const (
	MaxPrice = 1_000_000
	MaxQty   = 1_000_000
)

var out = bufio.NewWriterSize(os.Stdout, 1<<16)

func main() {
	engine := NewEngine()
	sc := bufio.NewScanner(os.Stdin)
	defer out.Flush()
	for sc.Scan() {
		fields := strings.Fields(sc.Text())
		if len(fields) == 0 {
			continue
		}
		dispatch(engine, fields)
		engine.RunStops()
	}
}

func num(s string) int {
	n, err := strconv.Atoi(s)
	if err != nil {
		return -1
	}
	return n
}

func parseSide(s string) (Side, bool) {
	switch s {
	case "B":
		return Buy, true
	case "S":
		return Sell, true
	}
	return Buy, false
}

func dispatch(e *Engine, f []string) {
	switch {
	case f[0] == "L" && (len(f) == 6 || len(f) == 7):
		side, ok := parseSide(f[3])
		flag := ""
		if len(f) == 7 {
			flag = f[6]
		}
		if !ok || (flag != "" && flag != "IOC" && flag != "FOK" && flag != "POST") {
			fmt.Fprintf(out, "R %s bad\n", f[1])
			return
		}
		e.Limit(num(f[1]), f[2], side, num(f[4]), num(f[5]), flag)
	case f[0] == "M" && len(f) == 5:
		side, ok := parseSide(f[3])
		if !ok {
			fmt.Fprintf(out, "R %s bad\n", f[1])
			return
		}
		e.Market(num(f[1]), f[2], side, num(f[4]))
	case f[0] == "S" && len(f) == 6:
		side, ok := parseSide(f[3])
		if !ok {
			fmt.Fprintf(out, "R %s bad\n", f[1])
			return
		}
		e.Stop(num(f[1]), f[2], side, num(f[4]), num(f[5]))
	case f[0] == "C" && len(f) == 2:
		e.Cancel(num(f[1]))
	case f[0] == "A" && len(f) == 4:
		e.Amend(num(f[1]), num(f[2]), num(f[3]))
	case f[0] == "X" && len(f) == 2:
		e.CancelOwner(f[1])
	case f[0] == "D" && len(f) == 2:
		e.Depth(num(f[1]))
	case f[0] == "Q" && len(f) == 2:
		e.Queue(num(f[1]))
	default:
		fmt.Fprintln(out, "R ? bad")
	}
}
