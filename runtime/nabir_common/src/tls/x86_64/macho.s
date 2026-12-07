/*
 * nabi_tls and nabi_tls_addr, Mach-O: x86_64-apple-darwin.
 * The block is a TLV descriptor in __thread_vars; the accessor
 * tail-calls its thunk with the descriptor in rdi. size: the block's
 * size. AT&T syntax.
 */
.tbss _nabi_tls$tlv$init, {size}, 3
.section __DATA,__thread_vars,thread_local_variables
.globl _nabi_tls
_nabi_tls:
.quad __tlv_bootstrap
.quad 0
.quad _nabi_tls$tlv$init
.text
.private_extern _nabi_tls_addr
.globl _nabi_tls_addr
.p2align 4
_nabi_tls_addr:
movq _nabi_tls@TLVP(%rip), %rdi
/* The thunk returns the address in rax. */
jmpq *(%rdi)
