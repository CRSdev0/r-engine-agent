// Conforming C++17 global operator new / operator delete overrides for Windows x86-64 MSVC,
// routing Luau compiler C++ allocations through mimalloc while preserving standard C++
// semantics: std::get_new_handler(), std::bad_alloc on failure, nullptr on std::nothrow,
// and full over-aligned (std::align_val_t) support.
//
// Also synchronizes mimalloc's eager-commit option via Windows InitOnceExecuteOnce so
// static initializers or concurrent threads never race on the first allocation.

#include <cstddef>
#include <cstdint>
#include <atomic>
#include <new>

extern "C" {
void* mi_malloc(std::size_t size);
void* mi_malloc_aligned(std::size_t size, std::size_t alignment);
void mi_free(void* p);
void mi_option_set_enabled_default(int option, bool enable);

// Windows InitOnceExecuteOnce (avoids pulling in all of <windows.h>)
struct REngineInitOnce {
    void* ptr;
};
using REngineInitOnceFn = int(__stdcall*)(REngineInitOnce*, void*, void**);
__declspec(dllimport) int __stdcall InitOnceExecuteOnce(
    REngineInitOnce* init_once,
    REngineInitOnceFn init_fn,
    void* parameter,
    void** context
);
}

namespace {

constexpr int kMiOptionEagerCommit = 3;
REngineInitOnce g_eager_commit_once = { nullptr };
std::atomic<std::uint64_t> g_cpp_allocations{ 0 };

int __stdcall init_eager_commit_callback(REngineInitOnce*, void*, void**) {
    mi_option_set_enabled_default(kMiOptionEagerCommit, false);
    return 1;
}

inline void ensure_commit_as_filled() noexcept {
    InitOnceExecuteOnce(&g_eager_commit_once, &init_eager_commit_callback, nullptr, nullptr);
}

inline void* alloc_plain_or_throw(std::size_t size) {
    ensure_commit_as_filled();
    g_cpp_allocations.fetch_add(1, std::memory_order_relaxed);
    const std::size_t request = size == 0 ? 1 : size;
    for (;;) {
        if (void* ptr = mi_malloc(request)) {
            return ptr;
        }
        std::new_handler handler = std::get_new_handler();
        if (!handler) {
            throw std::bad_alloc();
        }
        handler();
    }
}

inline void* alloc_aligned_or_throw(std::size_t size, std::align_val_t align) {
    ensure_commit_as_filled();
    g_cpp_allocations.fetch_add(1, std::memory_order_relaxed);
    const std::size_t request = size == 0 ? 1 : size;
    const std::size_t alignment = static_cast<std::size_t>(align);
    for (;;) {
        if (void* ptr = mi_malloc_aligned(request, alignment)) {
            return ptr;
        }
        std::new_handler handler = std::get_new_handler();
        if (!handler) {
            throw std::bad_alloc();
        }
        handler();
    }
}

} // namespace

extern "C" void r_engine_mi_commit_as_filled() {
    ensure_commit_as_filled();
}

extern "C" std::uint64_t r_engine_cpp_heap_allocations() {
    return g_cpp_allocations.load(std::memory_order_relaxed);
}

// --- Plain scalar & array new / delete ---

void* operator new(std::size_t size) {
    return alloc_plain_or_throw(size);
}

void* operator new[](std::size_t size) {
    return alloc_plain_or_throw(size);
}

void* operator new(std::size_t size, const std::nothrow_t&) noexcept {
    try {
        return alloc_plain_or_throw(size);
    } catch (...) {
        // (whatever was thrown: a new handler may throw any type, and nothing leaves a noexcept function)
        return nullptr;
    }
}

void* operator new[](std::size_t size, const std::nothrow_t&) noexcept {
    try {
        return alloc_plain_or_throw(size);
    } catch (...) {
        // (whatever was thrown: a new handler may throw any type, and nothing leaves a noexcept function)
        return nullptr;
    }
}

void operator delete(void* ptr) noexcept {
    mi_free(ptr);
}

void operator delete[](void* ptr) noexcept {
    mi_free(ptr);
}

void operator delete(void* ptr, std::size_t) noexcept {
    mi_free(ptr);
}

void operator delete[](void* ptr, std::size_t) noexcept {
    mi_free(ptr);
}

void operator delete(void* ptr, const std::nothrow_t&) noexcept {
    mi_free(ptr);
}

void operator delete[](void* ptr, const std::nothrow_t&) noexcept {
    mi_free(ptr);
}

// --- C++17 over-aligned new / delete ---

void* operator new(std::size_t size, std::align_val_t align) {
    return alloc_aligned_or_throw(size, align);
}

void* operator new[](std::size_t size, std::align_val_t align) {
    return alloc_aligned_or_throw(size, align);
}

void* operator new(std::size_t size, std::align_val_t align, const std::nothrow_t&) noexcept {
    try {
        return alloc_aligned_or_throw(size, align);
    } catch (...) {
        // (whatever was thrown: a new handler may throw any type, and nothing leaves a noexcept function)
        return nullptr;
    }
}

void* operator new[](std::size_t size, std::align_val_t align, const std::nothrow_t&) noexcept {
    try {
        return alloc_aligned_or_throw(size, align);
    } catch (...) {
        // (whatever was thrown: a new handler may throw any type, and nothing leaves a noexcept function)
        return nullptr;
    }
}

void operator delete(void* ptr, std::align_val_t) noexcept {
    mi_free(ptr);
}

void operator delete[](void* ptr, std::align_val_t) noexcept {
    mi_free(ptr);
}

void operator delete(void* ptr, std::size_t, std::align_val_t) noexcept {
    mi_free(ptr);
}

void operator delete[](void* ptr, std::size_t, std::align_val_t) noexcept {
    mi_free(ptr);
}

void operator delete(void* ptr, std::align_val_t, const std::nothrow_t&) noexcept {
    mi_free(ptr);
}

void operator delete[](void* ptr, std::align_val_t, const std::nothrow_t&) noexcept {
    mi_free(ptr);
}

// --- Test helpers (verified by Rust unit tests in src/main.rs) ---

extern "C" void* r_engine_cpp_test_new(std::size_t size) {
    return ::operator new(size);
}

extern "C" void r_engine_cpp_test_delete(void* ptr) {
    ::operator delete(ptr);
}

extern "C" void* r_engine_cpp_test_new_aligned(std::size_t size, std::size_t align) {
    return ::operator new(size, static_cast<std::align_val_t>(align));
}

extern "C" void r_engine_cpp_test_delete_aligned(void* ptr, std::size_t align) {
    ::operator delete(ptr, static_cast<std::align_val_t>(align));
}

extern "C" int r_engine_cpp_test_nothrow_oom() {
    void* p = ::operator new(static_cast<std::size_t>(1) << 60, std::nothrow);
    if (p != nullptr) {
        ::operator delete(p);
        return 0;
    }
    void* pa = ::operator new(static_cast<std::size_t>(1) << 60, std::align_val_t{64}, std::nothrow);
    if (pa != nullptr) {
        ::operator delete(pa, std::align_val_t{64});
        return 0;
    }
    return 1;
}

namespace {
[[noreturn]] void throwing_handler() {
    // (not std::bad_alloc nor derived from it)
    throw 7;
}
} // namespace

// A new handler that throws something other than std::bad_alloc: each of the four nothrow forms answers nullptr
// (caught only as std::bad_alloc, the exception left a noexcept function and the process was terminated).
extern "C" int r_engine_cpp_test_nothrow_handler_throws() {
    const std::size_t huge = static_cast<std::size_t>(1) << 60;
    std::new_handler before = std::set_new_handler(&throwing_handler);
    void* plain = ::operator new(huge, std::nothrow);
    void* array = ::operator new[](huge, std::nothrow);
    void* aligned = ::operator new(huge, std::align_val_t{64}, std::nothrow);
    void* aligned_array = ::operator new[](huge, std::align_val_t{64}, std::nothrow);
    std::set_new_handler(before);
    return plain == nullptr && array == nullptr && aligned == nullptr && aligned_array == nullptr ? 1 : 0;
}

extern "C" int r_engine_cpp_test_throwing_oom() {
    try {
        void* p = ::operator new(static_cast<std::size_t>(1) << 60);
        ::operator delete(p);
        return 0;
    } catch (const std::bad_alloc&) {
        return 1;
    }
}
