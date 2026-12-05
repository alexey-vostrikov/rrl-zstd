000000000002bf60 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend>:
   2bf60:	55                   	push   %rbp
   2bf61:	41 57                	push   %r15
   2bf63:	41 56                	push   %r14
   2bf65:	41 55                	push   %r13
   2bf67:	41 54                	push   %r12
   2bf69:	53                   	push   %rbx
   2bf6a:	48 83 ec 68          	sub    $0x68,%rsp
   2bf6e:	48 89 d3             	mov    %rdx,%rbx
   2bf71:	48 89 74 24 38       	mov    %rsi,0x38(%rsp)
   2bf76:	48 89 fa             	mov    %rdi,%rdx
   2bf79:	4c 8b 57 68          	mov    0x68(%rdi),%r10
   2bf7d:	48 8b 7f 48          	mov    0x48(%rdi),%rdi
   2bf81:	48 8b 42 50          	mov    0x50(%rdx),%rax
   2bf85:	48 89 7c 24 18       	mov    %rdi,0x18(%rsp)
   2bf8a:	48 21 cf             	and    %rcx,%rdi
   2bf8d:	4c 8d 1c 7d 01 00 00 	lea    0x1(,%rdi,2),%r11
   2bf94:	00 
   2bf95:	48 01 ff             	add    %rdi,%rdi
   2bf98:	48 89 54 24 08       	mov    %rdx,0x8(%rsp)
   2bf9d:	4c 8b 72 60          	mov    0x60(%rdx),%r14
   2bfa1:	4d 39 d6             	cmp    %r10,%r14
   2bfa4:	4c 89 14 24          	mov    %r10,(%rsp)
   2bfa8:	4d 0f 46 f2          	cmovbe %r10,%r14
   2bfac:	48 8d 51 09          	lea    0x9(%rcx),%rdx
   2bfb0:	31 f6                	xor    %esi,%esi
   2bfb2:	49 89 ca             	mov    %rcx,%r10
   2bfb5:	4d 29 f2             	sub    %r14,%r10
   2bfb8:	49 0f 43 f2          	cmovae %r10,%rsi
   2bfbc:	49 89 ca             	mov    %rcx,%r10
   2bfbf:	49 29 c2             	sub    %rax,%r10
   2bfc2:	48 39 c6             	cmp    %rax,%rsi
   2bfc5:	4d 0f 46 d6          	cmovbe %r14,%r10
   2bfc9:	49 83 fa 01          	cmp    $0x1,%r10
   2bfcd:	49 83 d2 00          	adc    $0x0,%r10
   2bfd1:	4c 89 54 24 30       	mov    %r10,0x30(%rsp)
   2bfd6:	49 39 c8             	cmp    %rcx,%r8
   2bfd9:	0f 83 a7 02 00 00    	jae    2c286 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x326>
   2bfdf:	45 85 c9             	test   %r9d,%r9d
   2bfe2:	0f 84 9e 02 00 00    	je     2c286 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x326>
   2bfe8:	4c 3b 44 24 30       	cmp    0x30(%rsp),%r8
   2bfed:	0f 82 93 02 00 00    	jb     2c286 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x326>
   2bff3:	48 8b 04 24          	mov    (%rsp),%rax
   2bff7:	48 8d 34 18          	lea    (%rax,%rbx,1),%rsi
   2bffb:	48 89 74 24 40       	mov    %rsi,0x40(%rsp)
   2c000:	48 89 ce             	mov    %rcx,%rsi
   2c003:	48 29 c6             	sub    %rax,%rsi
   2c006:	48 89 74 24 50       	mov    %rsi,0x50(%rsp)
   2c00b:	48 8b 44 24 08       	mov    0x8(%rsp),%rax
   2c010:	4c 8b 70 20          	mov    0x20(%rax),%r14
   2c014:	48 8b 70 28          	mov    0x28(%rax),%rsi
   2c018:	b8 08 00 00 00       	mov    $0x8,%eax
   2c01d:	31 ed                	xor    %ebp,%ebp
   2c01f:	45 31 e4             	xor    %r12d,%r12d
   2c022:	4d 89 da             	mov    %r11,%r10
   2c025:	48 89 74 24 10       	mov    %rsi,0x10(%rsp)
   2c02a:	48 89 4c 24 48       	mov    %rcx,0x48(%rsp)
   2c02f:	4c 89 74 24 28       	mov    %r14,0x28(%rsp)
   2c034:	66 66 66 2e 0f 1f 84 	data16 data16 nopw %cs:0x0(%rax,%rax,1)
   2c03b:	00 00 00 00 00 
   2c040:	4d 89 d6             	mov    %r10,%r14
   2c043:	49 39 ec             	cmp    %rbp,%r12
   2c046:	48 89 6c 24 60       	mov    %rbp,0x60(%rsp)
   2c04b:	4c 89 64 24 58       	mov    %r12,0x58(%rsp)
   2c050:	49 0f 42 ec          	cmovb  %r12,%rbp
   2c054:	48 8b 4c 24 50       	mov    0x50(%rsp),%rcx
   2c059:	4c 8d 3c 29          	lea    (%rcx,%rbp,1),%r15
   2c05d:	49 89 ec             	mov    %rbp,%r12
   2c060:	48 8b 34 24          	mov    (%rsp),%rsi
   2c064:	49 29 f4             	sub    %rsi,%r12
   2c067:	4d 01 c4             	add    %r8,%r12
   2c06a:	4d 39 fc             	cmp    %r15,%r12
   2c06d:	4c 89 f9             	mov    %r15,%rcx
   2c070:	49 0f 47 cc          	cmova  %r12,%rcx
   2c074:	49 89 da             	mov    %rbx,%r10
   2c077:	41 bb 00 00 00 00    	mov    $0x0,%r11d
   2c07d:	49 29 ca             	sub    %rcx,%r10
   2c080:	b9 00 00 00 00       	mov    $0x0,%ecx
   2c085:	4c 0f 42 d1          	cmovb  %rcx,%r10
   2c089:	0f 86 dc 00 00 00    	jbe    2c16b <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x20b>
   2c08f:	4d 89 d5             	mov    %r10,%r13
   2c092:	4d 01 fd             	add    %r15,%r13
   2c095:	0f 82 5d 02 00 00    	jb     2c2f8 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x398>
   2c09b:	49 39 dd             	cmp    %rbx,%r13
   2c09e:	0f 87 54 02 00 00    	ja     2c2f8 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x398>
   2c0a4:	4d 89 d5             	mov    %r10,%r13
   2c0a7:	4d 01 e5             	add    %r12,%r13
   2c0aa:	0f 82 5e 02 00 00    	jb     2c30e <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x3ae>
   2c0b0:	49 39 dd             	cmp    %rbx,%r13
   2c0b3:	0f 87 55 02 00 00    	ja     2c30e <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x3ae>
   2c0b9:	48 8b 4c 24 38       	mov    0x38(%rsp),%rcx
   2c0be:	49 01 cf             	add    %rcx,%r15
   2c0c1:	49 01 cc             	add    %rcx,%r12
   2c0c4:	4d 89 d5             	mov    %r10,%r13
   2c0c7:	49 c1 ed 03          	shr    $0x3,%r13
   2c0cb:	74 4c                	je     2c119 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x1b9>
   2c0cd:	4c 89 74 24 20       	mov    %r14,0x20(%rsp)
   2c0d2:	4c 89 d1             	mov    %r10,%rcx
   2c0d5:	48 be f8 ff ff ff ff 	movabs $0x7ffffffffffffff8,%rsi
   2c0dc:	ff ff 7f 
   2c0df:	48 21 f1             	and    %rsi,%rcx
   2c0e2:	49 f7 dd             	neg    %r13
   2c0e5:	45 31 db             	xor    %r11d,%r11d
   2c0e8:	0f 1f 84 00 00 00 00 	nopl   0x0(%rax,%rax,1)
   2c0ef:	00 
   2c0f0:	4b 8b 34 1f          	mov    (%r15,%r11,1),%rsi
   2c0f4:	4b 3b 34 1c          	cmp    (%r12,%r11,1),%rsi
   2c0f8:	75 4e                	jne    2c148 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x1e8>
   2c0fa:	49 83 c3 08          	add    $0x8,%r11
   2c0fe:	49 ff c5             	inc    %r13
   2c101:	75 ed                	jne    2c0f0 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x190>
   2c103:	49 89 cb             	mov    %rcx,%r11
   2c106:	4c 8b 74 24 20       	mov    0x20(%rsp),%r14
   2c10b:	48 8b 34 24          	mov    (%rsp),%rsi
   2c10f:	4d 29 da             	sub    %r11,%r10
   2c112:	75 0d                	jne    2c121 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x1c1>
   2c114:	45 31 ed             	xor    %r13d,%r13d
   2c117:	eb 4f                	jmp    2c168 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x208>
   2c119:	45 31 db             	xor    %r11d,%r11d
   2c11c:	4d 29 da             	sub    %r11,%r10
   2c11f:	74 f3                	je     2c114 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x1b4>
   2c121:	4d 01 df             	add    %r11,%r15
   2c124:	4d 01 dc             	add    %r11,%r12
   2c127:	45 31 ed             	xor    %r13d,%r13d
   2c12a:	66 0f 1f 44 00 00    	nopw   0x0(%rax,%rax,1)
   2c130:	43 0f b6 0c 2f       	movzbl (%r15,%r13,1),%ecx
   2c135:	43 3a 0c 2c          	cmp    (%r12,%r13,1),%cl
   2c139:	75 2d                	jne    2c168 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x208>
   2c13b:	49 ff c5             	inc    %r13
   2c13e:	4d 39 ea             	cmp    %r13,%r10
   2c141:	75 ed                	jne    2c130 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x1d0>
   2c143:	4d 89 d5             	mov    %r10,%r13
   2c146:	eb 20                	jmp    2c168 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x208>
   2c148:	4b 8b 0c 1c          	mov    (%r12,%r11,1),%rcx
   2c14c:	4b 33 0c 1f          	xor    (%r15,%r11,1),%rcx
   2c150:	41 bd 40 00 00 00    	mov    $0x40,%r13d
   2c156:	f3 4c 0f bc e9       	tzcnt  %rcx,%r13
   2c15b:	41 c1 ed 03          	shr    $0x3,%r13d
   2c15f:	4c 8b 74 24 20       	mov    0x20(%rsp),%r14
   2c164:	48 8b 34 24          	mov    (%rsp),%rsi
   2c168:	4d 01 eb             	add    %r13,%r11
   2c16b:	49 01 eb             	add    %rbp,%r11
   2c16e:	48 89 d1             	mov    %rdx,%rcx
   2c171:	4c 29 c1             	sub    %r8,%rcx
   2c174:	4f 8d 24 03          	lea    (%r11,%r8,1),%r12
   2c178:	49 39 cb             	cmp    %rcx,%r11
   2c17b:	48 89 d1             	mov    %rdx,%rcx
   2c17e:	49 0f 47 cc          	cmova  %r12,%rcx
   2c182:	49 39 c3             	cmp    %rax,%r11
   2c185:	49 0f 47 c3          	cmova  %r11,%rax
   2c189:	48 0f 47 d1          	cmova  %rcx,%rdx
   2c18d:	48 8b 4c 24 48       	mov    0x48(%rsp),%rcx
   2c192:	4d 8d 2c 0b          	lea    (%r11,%rcx,1),%r13
   2c196:	4c 3b 6c 24 40       	cmp    0x40(%rsp),%r13
   2c19b:	0f 84 f8 00 00 00    	je     2c299 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x339>
   2c1a1:	49 29 f4             	sub    %rsi,%r12
   2c1a4:	49 39 dc             	cmp    %rbx,%r12
   2c1a7:	0f 83 77 01 00 00    	jae    2c324 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x3c4>
   2c1ad:	49 29 f5             	sub    %rsi,%r13
   2c1b0:	49 39 dd             	cmp    %rbx,%r13
   2c1b3:	0f 83 7e 01 00 00    	jae    2c337 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x3d7>
   2c1b9:	4d 89 c7             	mov    %r8,%r15
   2c1bc:	4c 23 7c 24 18       	and    0x18(%rsp),%r15
   2c1c1:	4c 8b 54 24 38       	mov    0x38(%rsp),%r10
   2c1c6:	43 0f b6 34 22       	movzbl (%r10,%r12,1),%esi
   2c1cb:	43 3a 34 2a          	cmp    (%r10,%r13,1),%sil
   2c1cf:	73 5f                	jae    2c230 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x2d0>
   2c1d1:	48 8b 74 24 10       	mov    0x10(%rsp),%rsi
   2c1d6:	48 39 f7             	cmp    %rsi,%rdi
   2c1d9:	0f 83 7b 01 00 00    	jae    2c35a <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x3fa>
   2c1df:	4d 89 f2             	mov    %r14,%r10
   2c1e2:	4c 8b 74 24 28       	mov    0x28(%rsp),%r14
   2c1e7:	45 89 04 be          	mov    %r8d,(%r14,%rdi,4)
   2c1eb:	4c 3b 84 24 a0 00 00 	cmp    0xa0(%rsp),%r8
   2c1f2:	00 
   2c1f3:	4c 8b 64 24 58       	mov    0x58(%rsp),%r12
   2c1f8:	0f 86 a5 00 00 00    	jbe    2c2a3 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x343>
   2c1fe:	4a 8d 3c 7d 01 00 00 	lea    0x1(,%r15,2),%rdi
   2c205:	00 
   2c206:	48 39 f7             	cmp    %rsi,%rdi
   2c209:	0f 83 58 01 00 00    	jae    2c367 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x407>
   2c20f:	4c 89 dd             	mov    %r11,%rbp
   2c212:	49 89 ff             	mov    %rdi,%r15
   2c215:	47 8b 04 be          	mov    (%r14,%r15,4),%r8d
   2c219:	4c 39 c1             	cmp    %r8,%rcx
   2c21c:	77 56                	ja     2c274 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x314>
   2c21e:	e9 9c 00 00 00       	jmpq   2c2bf <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x35f>
   2c223:	66 66 66 66 2e 0f 1f 	data16 data16 data16 nopw %cs:0x0(%rax,%rax,1)
   2c22a:	84 00 00 00 00 00 
   2c230:	48 8b 74 24 10       	mov    0x10(%rsp),%rsi
   2c235:	4d 89 f2             	mov    %r14,%r10
   2c238:	49 39 f6             	cmp    %rsi,%r14
   2c23b:	0f 83 09 01 00 00    	jae    2c34a <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x3ea>
   2c241:	4c 8b 74 24 28       	mov    0x28(%rsp),%r14
   2c246:	47 89 04 96          	mov    %r8d,(%r14,%r10,4)
   2c24a:	4c 3b 84 24 a0 00 00 	cmp    0xa0(%rsp),%r8
   2c251:	00 
   2c252:	48 8b 6c 24 60       	mov    0x60(%rsp),%rbp
   2c257:	76 59                	jbe    2c2b2 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x352>
   2c259:	4d 01 ff             	add    %r15,%r15
   2c25c:	49 39 f7             	cmp    %rsi,%r15
   2c25f:	0f 83 0f 01 00 00    	jae    2c374 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x414>
   2c265:	4d 89 fa             	mov    %r15,%r10
   2c268:	4d 89 dc             	mov    %r11,%r12
   2c26b:	47 8b 04 be          	mov    (%r14,%r15,4),%r8d
   2c26f:	4c 39 c1             	cmp    %r8,%rcx
   2c272:	76 4b                	jbe    2c2bf <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x35f>
   2c274:	41 ff c9             	dec    %r9d
   2c277:	74 46                	je     2c2bf <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x35f>
   2c279:	4c 39 44 24 30       	cmp    %r8,0x30(%rsp)
   2c27e:	0f 86 bc fd ff ff    	jbe    2c040 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0xe0>
   2c284:	eb 39                	jmp    2c2bf <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x35f>
   2c286:	48 8b 44 24 08       	mov    0x8(%rsp),%rax
   2c28b:	48 8b 70 28          	mov    0x28(%rax),%rsi
   2c28f:	b8 08 00 00 00       	mov    $0x8,%eax
   2c294:	4d 89 da             	mov    %r11,%r10
   2c297:	eb 26                	jmp    2c2bf <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x35f>
   2c299:	48 8b 74 24 10       	mov    0x10(%rsp),%rsi
   2c29e:	4d 89 f2             	mov    %r14,%r10
   2c2a1:	eb 1c                	jmp    2c2bf <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x35f>
   2c2a3:	48 8b 4c 24 18       	mov    0x18(%rsp),%rcx
   2c2a8:	48 8d 3c 4d 02 00 00 	lea    0x2(,%rcx,2),%rdi
   2c2af:	00 
   2c2b0:	eb 0d                	jmp    2c2bf <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x35f>
   2c2b2:	48 8b 4c 24 18       	mov    0x18(%rsp),%rcx
   2c2b7:	4c 8d 14 4d 02 00 00 	lea    0x2(,%rcx,2),%r10
   2c2be:	00 
   2c2bf:	48 39 f7             	cmp    %rsi,%rdi
   2c2c2:	0f 83 bc 00 00 00    	jae    2c384 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x424>
   2c2c8:	48 8b 4c 24 08       	mov    0x8(%rsp),%rcx
   2c2cd:	48 8b 49 20          	mov    0x20(%rcx),%rcx
   2c2d1:	c7 04 b9 00 00 00 00 	movl   $0x0,(%rcx,%rdi,4)
   2c2d8:	49 39 f2             	cmp    %rsi,%r10
   2c2db:	0f 83 b0 00 00 00    	jae    2c391 <_RNvMs2_NtNtCs4WnkV5L3oSF_6ruzstd8encoding15match_generatorNtB5_6BtTree7descend+0x431>
   2c2e1:	42 c7 04 91 00 00 00 	movl   $0x0,(%rcx,%r10,4)
   2c2e8:	00 
   2c2e9:	48 83 c4 68          	add    $0x68,%rsp
   2c2ed:	5b                   	pop    %rbx
   2c2ee:	41 5c                	pop    %r12
   2c2f0:	41 5d                	pop    %r13
   2c2f2:	41 5e                	pop    %r14
   2c2f4:	41 5f                	pop    %r15
   2c2f6:	5d                   	pop    %rbp
   2c2f7:	c3                   	retq   
   2c2f8:	48 8d 0d 11 50 05 00 	lea    0x55011(%rip),%rcx        # 81310 <anon.af366db4f657e616a633a7ccf99cc1bf.19.llvm.15611905025324488632+0x830>
   2c2ff:	4c 89 ff             	mov    %r15,%rdi
   2c302:	4c 89 ee             	mov    %r13,%rsi
   2c305:	48 89 da             	mov    %rbx,%rdx
   2c308:	ff 15 e2 7e 05 00    	callq  *0x57ee2(%rip)        # 841f0 <_DYNAMIC+0x250>
   2c30e:	48 8d 0d e3 4f 05 00 	lea    0x54fe3(%rip),%rcx        # 812f8 <anon.af366db4f657e616a633a7ccf99cc1bf.19.llvm.15611905025324488632+0x818>
   2c315:	4c 89 e7             	mov    %r12,%rdi
   2c318:	4c 89 ee             	mov    %r13,%rsi
   2c31b:	48 89 da             	mov    %rbx,%rdx
   2c31e:	ff 15 cc 7e 05 00    	callq  *0x57ecc(%rip)        # 841f0 <_DYNAMIC+0x250>
   2c324:	48 8d 15 95 4b 05 00 	lea    0x54b95(%rip),%rdx        # 80ec0 <anon.af366db4f657e616a633a7ccf99cc1bf.19.llvm.15611905025324488632+0x3e0>
   2c32b:	4c 89 e7             	mov    %r12,%rdi
   2c32e:	48 89 de             	mov    %rbx,%rsi
   2c331:	ff 15 c9 7e 05 00    	callq  *0x57ec9(%rip)        # 84200 <_DYNAMIC+0x260>
   2c337:	48 8d 15 9a 4b 05 00 	lea    0x54b9a(%rip),%rdx        # 80ed8 <anon.af366db4f657e616a633a7ccf99cc1bf.19.llvm.15611905025324488632+0x3f8>
   2c33e:	4c 89 ef             	mov    %r13,%rdi
   2c341:	48 89 de             	mov    %rbx,%rsi
   2c344:	ff 15 b6 7e 05 00    	callq  *0x57eb6(%rip)        # 84200 <_DYNAMIC+0x260>
   2c34a:	48 8d 15 9f 4b 05 00 	lea    0x54b9f(%rip),%rdx        # 80ef0 <anon.af366db4f657e616a633a7ccf99cc1bf.19.llvm.15611905025324488632+0x410>
   2c351:	4c 89 d7             	mov    %r10,%rdi
   2c354:	ff 15 a6 7e 05 00    	callq  *0x57ea6(%rip)        # 84200 <_DYNAMIC+0x260>
   2c35a:	48 8d 15 bf 4b 05 00 	lea    0x54bbf(%rip),%rdx        # 80f20 <anon.af366db4f657e616a633a7ccf99cc1bf.19.llvm.15611905025324488632+0x440>
   2c361:	ff 15 99 7e 05 00    	callq  *0x57e99(%rip)        # 84200 <_DYNAMIC+0x260>
   2c367:	48 8d 15 ca 4b 05 00 	lea    0x54bca(%rip),%rdx        # 80f38 <anon.af366db4f657e616a633a7ccf99cc1bf.19.llvm.15611905025324488632+0x458>
   2c36e:	ff 15 8c 7e 05 00    	callq  *0x57e8c(%rip)        # 84200 <_DYNAMIC+0x260>
   2c374:	48 8d 15 8d 4b 05 00 	lea    0x54b8d(%rip),%rdx        # 80f08 <anon.af366db4f657e616a633a7ccf99cc1bf.19.llvm.15611905025324488632+0x428>
   2c37b:	4c 89 ff             	mov    %r15,%rdi
   2c37e:	ff 15 7c 7e 05 00    	callq  *0x57e7c(%rip)        # 84200 <_DYNAMIC+0x260>
   2c384:	48 8d 15 c5 4b 05 00 	lea    0x54bc5(%rip),%rdx        # 80f50 <anon.af366db4f657e616a633a7ccf99cc1bf.19.llvm.15611905025324488632+0x470>
   2c38b:	ff 15 6f 7e 05 00    	callq  *0x57e6f(%rip)        # 84200 <_DYNAMIC+0x260>
   2c391:	48 8d 15 d0 4b 05 00 	lea    0x54bd0(%rip),%rdx        # 80f68 <anon.af366db4f657e616a633a7ccf99cc1bf.19.llvm.15611905025324488632+0x488>
   2c398:	4c 89 d7             	mov    %r10,%rdi
   2c39b:	ff 15 5f 7e 05 00    	callq  *0x57e5f(%rip)        # 84200 <_DYNAMIC+0x260>
   2c3a1:	cc                   	int3   
   2c3a2:	cc                   	int3   
   2c3a3:	cc                   	int3   
   2c3a4:	cc                   	int3   
   2c3a5:	cc                   	int3   
   2c3a6:	cc                   	int3   
   2c3a7:	cc                   	int3   
   2c3a8:	cc                   	int3   
   2c3a9:	cc                   	int3   
   2c3aa:	cc                   	int3   
   2c3ab:	cc                   	int3   
   2c3ac:	cc                   	int3   
   2c3ad:	cc                   	int3   
   2c3ae:	cc                   	int3   
   2c3af:	cc                   	int3   

