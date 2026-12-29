// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The tables of an address space lie together in pages of its own.
 *
 * A table takes 512 bytes, or 2 KiB in the upper levels (asm/pgtable.h). They are cut from a page one after
 * the other, in the order in which they are made, those of one length from one page. A page is freed when all that was cut from it is, and the
 * rest of it was cut or given up: `pt_frag_refcount` counts that in parts of 512 bytes, as PowerPC's kernel
 * does with its tables. What is freed is not cut again while others of the page are in use. Such a page holds
 * one table at the least, which is what a page held before. A process made by fork has all its tables made
 * in one go, side by side.
 *
 * Linux keeps the lock of a table of pages in the record of its page, so the tables of a page share one: eight
 * tables of 256 KiB that were made together, where a processor's table has one for its 2 MiB. Whoever takes the
 * locks of two tables looks whether they are the same, as it does where all tables share one. A page is never
 * shared by two address spaces, as a fork takes the lock of a table of each.
 *
 * Whoever walks the tables without a lock does it under RCU or with interrupts off. So a page goes a grace
 * period after the last of its tables was taken out of the one above. No table of it is cut anew meanwhile,
 * and all of them stay as they were.
 */

#include <linux/atomic.h>
#include <linux/gfp.h>
#include <linux/list.h>
#include <linux/mm.h>
#include <linux/pgtable.h>
#include <linux/rcupdate.h>
#include <linux/spinlock.h>

#include <asm/pgalloc.h>

/* The kernel's own, for what vmalloc maps. */
static struct hosted_tables of_kernel = {
	.lock = __SPIN_LOCK_UNLOCKED(of_kernel.lock),
};

static struct hosted_tables *tables_of(struct mm_struct *mm)
{
	return mm == &init_mm ? &of_kernel : &mm->context.tables;
}

static void page_goes(struct rcu_head *head)
{
	pagetable_dtor_free(container_of(head, struct ptdesc, pt_rcu_head));
}

/* `bytes` bytes at `table`, all in one page, are used no more. What was done to them is done before the page goes. */
static void part_goes(void *table, unsigned long bytes)
{
	struct ptdesc *page = virt_to_ptdesc(table);

	if (atomic_sub_and_test(bytes / HOSTED_TABLE_LEAST, &page->pt_frag_refcount))
		call_rcu(&page->pt_rcu_head, page_goes);
}

/* Nothing is cut from `rest` any more, the rest of a page. */
static void rest_goes(void *rest)
{
	if (rest)
		part_goes(rest, PAGE_SIZE - offset_in_page(rest));
}

/* A page with nothing in it, as many parts of which are in use as it has. */
static void *page_make(struct mm_struct *mm)
{
	gfp_t how = GFP_KERNEL | __GFP_ZERO | (mm == &init_mm ? 0 : __GFP_ACCOUNT);
	struct ptdesc *page = pagetable_alloc(how, 0);

	if (!page)
		return NULL;
	if (!pagetable_pte_ctor(mm, page)) {
		pagetable_free(page);
		return NULL;
	}
	if (mm == &init_mm)
		ptdesc_set_kernel(page);
	atomic_set(&page->pt_frag_refcount, PAGE_SIZE / HOSTED_TABLE_LEAST);
	return ptdesc_address(page);
}

/* What is left of the page that tables of `bytes` bytes are cut from. */
static void **rest_of(struct hosted_tables *tables, unsigned long bytes)
{
	return bytes == HOSTED_TABLE_LEAST ? &tables->small : &tables->large;
}

/* Where the rest of a page begins after the table at `table`, or NULL when it was the last. */
static void *after(void *table, unsigned long bytes)
{
	return offset_in_page(table) + bytes == PAGE_SIZE ? NULL : table + bytes;
}

void *hosted_table_make(struct mm_struct *mm, unsigned long bytes)
{
	struct hosted_tables *tables = tables_of(mm);
	void **rest = rest_of(tables, bytes);
	void *table, *given_up;

	spin_lock(&tables->lock);
	table = *rest;
	if (table)
		*rest = after(table, bytes);
	spin_unlock(&tables->lock);
	if (table)
		return table;

	table = page_make(mm);
	if (!table)
		return NULL;
	/* Another thread may have begun a page meanwhile: what is left of that is given up. */
	spin_lock(&tables->lock);
	given_up = *rest;
	*rest = after(table, bytes);
	spin_unlock(&tables->lock);
	rest_goes(given_up);
	return table;
}

void hosted_table_free(void *table, unsigned long bytes)
{
	part_goes(table, bytes);
}

void hosted_tables_begin(struct mm_struct *mm)
{
	/* What is there is a copy of the maker's. */
	mm->context.tables = (struct hosted_tables){};
	spin_lock_init(&mm->context.tables.lock);
}

void hosted_tables_end(struct mm_struct *mm)
{
	rest_goes(mm->context.tables.small);
	rest_goes(mm->context.tables.large);
	mm->context.tables.small = mm->context.tables.large = NULL;
}

pmd_t *hosted_pmd_of(struct mm_struct *mm, unsigned long address, unsigned long end, unsigned long *next)
{
	pgd_t *pgd = pgd_offset(mm, address);
	p4d_t *p4d;
	pud_t *pud;

	if (pgd_none(pgdp_get(pgd))) {
		if (next)
			*next = pgd_addr_end(address, end);
		return NULL;
	}
	p4d = p4d_offset(pgd, address);
	if (p4d_none(p4dp_get(p4d))) {
		if (next)
			*next = p4d_addr_end(address, end);
		return NULL;
	}
	pud = pud_offset(p4d, address);
	if (pud_none(pudp_get(pud))) {
		if (next)
			*next = pud_addr_end(address, end);
		return NULL;
	}
	return pmd_offset(pud, address);
}

#ifdef CONFIG_TRANSPARENT_HUGEPAGE
/* The tables of `mm` that huge pages keep are in a list whose links are in the tables themselves. */
void pgtable_trans_huge_deposit(struct mm_struct *mm, pmd_t *pmdp, pgtable_t pgtable)
{
	struct list_head *link = (struct list_head *)pgtable;

	assert_spin_locked(pmd_lockptr(mm, pmdp));
	if (!pmd_huge_pte(mm, pmdp))
		INIT_LIST_HEAD(link);
	else
		list_add(link, (struct list_head *)pmd_huge_pte(mm, pmdp));
	pmd_huge_pte(mm, pmdp) = pgtable;
}

pgtable_t pgtable_trans_huge_withdraw(struct mm_struct *mm, pmd_t *pmdp)
{
	pgtable_t pgtable;
	struct list_head *link;

	assert_spin_locked(pmd_lockptr(mm, pmdp));
	pgtable = pmd_huge_pte(mm, pmdp);
	link = (struct list_head *)pgtable;
	if (list_empty(link)) {
		pmd_huge_pte(mm, pmdp) = NULL;
	} else {
		pmd_huge_pte(mm, pmdp) = (pgtable_t)link->next;
		list_del(link);
	}
	/* It is a table with nothing in it again. */
	memset(link, 0, sizeof(*link));
	return pgtable;
}
#endif
