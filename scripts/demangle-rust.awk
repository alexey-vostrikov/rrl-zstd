# Turn the legacy Rust symbols in callgrind output into readable paths.
#
# `c++filt` in bullseye leaves `_RNv...6ruzstd8encoding15match_generator...` alone, and the symbol
# column is the whole point of reading a profile. Legacy mangling writes every component as a
# decimal length followed by exactly that many characters, so a component can be trusted only when
# the digits in front of it state its own length. The parse walks from the end: take the longest
# tail that is preceded by a digit run equal to its own length, prepend it, repeat. The crate hash
# (`Cs7aa1L37IZI0`) and the `NtB5_` back-references fail that test and stop the walk, which is the
# behaviour wanted - they carry nothing.

# Length of the longest tail of `s` that is preceded by its own length; 0 when there is none.
# Sets `peel_name` and `peel_prefix_len`.
function peel(s,   L, i, j, digits, tail) {
    L = length(s)
    for (i = L; i >= 1; i--) {
        tail = L - i + 1
        j = i - 1
        digits = ""
        while (j >= 1 && substr(s, j, 1) ~ /[0-9]/) {
            digits = substr(s, j, 1) digits
            j--
        }
        if (digits != "" && (digits + 0) == tail) {
            peel_name = substr(s, i)
            peel_prefix_len = j
            return 1
        }
    }
    return 0
}

function demangle(sym,   out, prefix) {
    out = ""
    prefix = sym
    while (peel(prefix)) {
        out = (out == "") ? peel_name : peel_name "::" out
        prefix = substr(prefix, 1, peel_prefix_len)
    }
    # Closures behind a hash-marked namespace (`...CscORk35VNOtt_9framedump`) stop at the hash and
    # come out as the crate name alone. Skipping the marker to recover the rest was tried and
    # produced invented components (`7IZ`, `5VN`) - a wrong name is worse than a short one, so the
    # walk stays strict and the raw symbol is still in the callgrind file.
    return (out == "") ? "?" : out
}

{
    line = $0
    if (match(line, /\?\?\?:_[A-Za-z0-9_.]+/)) {
        # `demangle` runs `match` itself, so the position has to be kept before the call.
        start = RSTART
        span = RLENGTH
        sym = substr(line, start + 4, span - 4)
        line = substr(line, 1, start - 1) demangle(sym) substr(line, start + span)
    }
    print line
}
