// Luau's assertion hook (Luau/Common.h: Luau::assertHandler, which LUAU_ASSERT calls before it breaks) routed to the engine,
// which says what failed and where before the process stops (src/vm_assert.rs). The hook's function is inline with a static of
// its own, one for the whole program, so setting it here sets the VM's.

#include "Luau/Common.h"

extern "C" int r_engine_vm_assert_failed(const char* expression, const char* file, int line, const char* function);

extern "C" void r_engine_vm_assert_install()
{
    Luau::assertHandler() = r_engine_vm_assert_failed;
}
