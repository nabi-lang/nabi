/*
 * nabi_tls and nabi_tls_addr, ELF: riscv64 Linux. Initial exec, so a
 * shared object's block may sit anywhere in the static TLS area.
 * size: the block's size.
 */
.pushsection .tbss,"awT",@nobits
.p2align 3
.globl nabi_tls
.type nabi_tls,@object
.size nabi_tls,{size}
nabi_tls:
.zero {size}
.popsection
.globl nabi_tls_addr
.hidden nabi_tls_addr
.type nabi_tls_addr,@function
nabi_tls_addr:
1: auipc a0, %tls_ie_pcrel_hi(nabi_tls)
ld a0, %pcrel_lo(1b)(a0)
add a0, a0, tp
ret
