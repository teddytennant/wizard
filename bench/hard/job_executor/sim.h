#include "sync.h"
/* Run body as thread 1 under the given seed; aborts the process on deadlock or misuse. */
void sim_run(uint64_t seed, void (*body)(void));
/* Block the caller until every other thread is blocked on something. */
void sim_settle(void);
void sim_fail(const char *why);
extern const char *sim_name;
