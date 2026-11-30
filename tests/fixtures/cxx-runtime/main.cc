// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// K600-102 on-target proof for the libc++/libcxxrt/libunwind runtime.
//
// The base profile starts /init without file descriptors: the kernel debug console
// (DEBUG_WRITE, syscall 3) is the only output path a PID-1 program has. The program
// installs a std::streambuf over that syscall, so every line below is produced by
// std::ostream (iostream), not by a raw write.

#include <atomic>
#include <cstddef>
#include <iostream>
#include <locale>
#include <stdexcept>
#include <string>
#include <streambuf>

namespace {

long raven_debug_write(const char *text, unsigned long length)
{
    long result;
    __asm__ volatile("syscall"
                     : "=a"(result)
                     : "a"(3UL), "D"(text), "S"(length)
                     : "rcx", "r11", "memory");
    return result;
}

class RavenConsole : public std::streambuf {
protected:
    std::streamsize xsputn(const char *text, std::streamsize length) override
    {
        long written = raven_debug_write(text, static_cast<unsigned long>(length));
        return written > 0 ? written : 0;
    }

    int overflow(int character) override
    {
        if (character == traits_type::eof()) {
            return traits_type::not_eof(character);
        }
        char byte = static_cast<char>(character);
        return raven_debug_write(&byte, 1) == 1 ? character : traits_type::eof();
    }
};

// Intentionally leaked: std::cout is flushed by the library's static destructor at
// exit, after a stack streambuf would already be gone.
RavenConsole &console()
{
    static RavenConsole *instance = new RavenConsole();
    return *instance;
}

} // namespace

int main()
{
    std::cout.rdbuf(&console());

    std::string name = "ravenbsd";
    std::atomic<int> counter{0};
    ++counter;

    std::cout << "cxx-runtime: hello raven\n";
    std::cout << "cxx-runtime: string " << name << "\n";

    try {
        throw std::runtime_error("caught-error");
    } catch (const std::exception &error) {
        std::cout << "cxx-runtime: caught " << error.what() << "\n";
    }

    std::cout << "cxx-runtime: atomic " << counter.load() << "\n";

    const std::ctype<wchar_t> &wide = std::use_facet<std::ctype<wchar_t>>(std::locale());
    wchar_t upper = wide.toupper(L'r');
    std::cout << "cxx-runtime: rune " << (upper == L'R' ? "R" : "bad") << "\n";

    std::cout.flush();
    return 0;
}
