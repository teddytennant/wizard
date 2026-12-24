CFLAGS = -std=c11 -g -Wall -Wextra -pthread

test: test_executor.c executor.c sync.c executor.h sync.h
	$(CC) $(CFLAGS) test_executor.c executor.c sync.c -o test_executor
	timeout 20 ./test_executor

clean:
	rm -f test_executor
