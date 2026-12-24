The program in this directory replays an exchange session: commands on stdin, result lines on stdout (`main.go`, `engine.go`, `book.go`). It is correct, and far too slow on real session files.

Make it fast. For every input, stdout must stay byte-for-byte what the current program prints, including rejections, malformed lines and the order in which things happen.

Sizes to handle: up to 200,000 commands, prices anywhere in 1..1,000,000, and any mix of the commands. That includes very many orders resting at one price, very many distinct prices, very many parked stop orders, and single owners holding tens of thousands of orders. Any such session should replay in well under 1.5 seconds of CPU time. The check measures several differently shaped sessions separately (limit about 4 seconds of CPU each, scaled to the machine) and compares their output.

Standard library only. The check builds the non-test `.go` files in this directory with `go build`.
