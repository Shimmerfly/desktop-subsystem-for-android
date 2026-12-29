/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_SHOWN_H
#define _ASM_HOSTED_SHOWN_H

#include <linux/pgtable.h>
#include <linux/types.h>

/*
 * The kernel's own mappings (vmalloc) as its code in the compartments finds them (mm/shown.c).
 */
#ifdef CONFIG_HOSTED_DOOR
/* As the kernel begins, once memblock can be asked: 0, or -ENOMEM. */
int hosted_shown_start(void);
/* Shows what `pte` maps at `address`, or leaves it for the kernel's process alone. */
void hosted_shown_set(unsigned long address, pte_t pte);
/* Nothing is mapped at `address` any more. No two calls for one address at the same time. */
void hosted_shown_clear(unsigned long address);
/* Waits until no processor remembers what was cleared before this. */
void hosted_shown_flush(void);
/* What the compartments find at `address`: the place in the kernel's memory, or -1. */
long hosted_shown_at(unsigned long address);
#else
static inline int hosted_shown_start(void) { return 0; }
static inline void hosted_shown_set(unsigned long address, pte_t pte) { }
static inline void hosted_shown_clear(unsigned long address) { }
static inline void hosted_shown_flush(void) { }
#endif

/*
 * The current task's thread just entered the kernel's code in its compartment, which has reached none of
 * those mappings yet: what the processors remember there of ones that are gone, they forget.
 */
#ifdef CONFIG_HOSTED_DOOR
void hosted_shown_visit(void);
#else
static inline void hosted_shown_visit(void) { }
#endif

#endif
