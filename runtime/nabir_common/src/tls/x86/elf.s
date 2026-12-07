/*
 * nabi_tls and nabi_tls_addr, ELF: i686 Linux. Initial exec, so a
 * shared object's block may sit anywhere in the static TLS area; the
 * GOT from the return address. AT&T syntax (the assembler's
 * _GLOBAL_OFFSET_TABLE_ arithmetic). size: the block's size.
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
call 2f
2: popl %ecx
addl $_GLOBAL_OFFSET_TABLE_+(.-2b), %ecx
movl nabi_tls@GOTNTPOFF(%ecx), %eax
addl %gs:0, %eax
ret
