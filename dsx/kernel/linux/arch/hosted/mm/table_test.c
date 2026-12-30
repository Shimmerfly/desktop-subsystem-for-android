// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * nfr1_a_page_table_that_became_empty_goes_back_while_its_process_runs
 *
 * An address space has a page in each of many page tables, and lets go of what is in the first half of them, as
 * an allocator of a program does with memory it does not need now. Those tables are freed at once, the
 * others stay and their pages hold what they did, and the pages of the first can be used again. A page that held
 * only freed tables (tables.c) goes to the host with the other small free blocks (small.c).
 *
 * nfr1_page_tables_take_a_small_part_of_a_page_each
 *
 * All tables that so few pages need take as many pages as they fill, and not one each.
 */

#include <linux/init.h>
#include <linux/kthread.h>
#include <linux/mm.h>
#include <linux/mman.h>
#include <linux/page-flags.h>
#include <linux/pgtable.h>
#include <linux/rcupdate.h>
#include <linux/sched/mm.h>
#include <linux/uaccess.h>

#include <asm/report.h>

#include "../../../mm/internal.h"

#define AT	(1UL << 32)
/* Four pages of tables in each half. */
#define TABLES	((unsigned long)(4 * PAGE_SIZE / HOSTED_TABLE_LEAST))
#define HALF	(TABLES * PMD_SIZE)

/* The table of `at`, or NULL. Nobody else has the address space. */
static void *__init table_at(struct mm_struct *mm, unsigned long at)
{
	pmd_t *entry = hosted_pmd_of(mm, at, 0, NULL);
	pmd_t pmd = entry ? pmdp_get(entry) : __pmd(0);

	return pmd_none(pmd) || pmd_leaf(pmd) ? NULL : pmd_pgtable(pmd);
}

/* Whether the page is in a free block that the host has back. */
static bool __init host_has(struct page *page)
{
	unsigned long pfn = page_to_pfn(page);
	unsigned int order;

	for (order = 0; order < NR_PAGE_ORDERS; order++) {
		struct page *block = pfn_to_page(ALIGN_DOWN(pfn, 1UL << order));

		if (PageBuddy(block) && buddy_order(block) >= order)
			return PageReported(block);
	}
	return false;
}

static const char *__init tables(struct mm_struct *mm)
{
	unsigned long at, before, word, pages = 0;
	struct page *middle;
	void *other, *last = NULL;

	if (vm_mmap(NULL, AT, 2 * HALF, PROT_READ | PROT_WRITE,
		    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, 0) != AT)
		return "no memory was mapped";
	/* Small pages, so that there are tables. */
	if (IS_ENABLED(CONFIG_TRANSPARENT_HUGEPAGE) &&
	    do_madvise(mm, AT, 2 * HALF, MADV_NOHUGEPAGE))
		return "huge pages could not be turned off";
	for (at = AT; at < AT + 2 * HALF; at += PMD_SIZE)
		if (put_user(at, (unsigned long __user *)at))
			return "a page could not be written";
	for (at = AT; at < AT + 2 * HALF; at += PMD_SIZE) {
		void *table = table_at(mm, at);

		if (!table || table == last)
			return "there is not a table for each page";
		/* They are made in this order, some of those above in between. */
		pages += !last || virt_to_page(table) != virt_to_page(last);
		last = table;
	}
	if (pages > 2 * TABLES * HOSTED_TABLE_LEAST / PAGE_SIZE + 2)
		return "the tables take more pages than they fill";
	middle = virt_to_page(table_at(mm, AT + HALF / 2));
	other = table_at(mm, AT + HALF);
	before = mm_pgtables_bytes(mm);
	if (do_madvise(mm, AT, HALF, MADV_DONTNEED))
		return "the pages were not let go of";
	for (at = AT; at < AT + HALF; at += PMD_SIZE)
		if (table_at(mm, at))
			return "an empty table is there still";
	if (mm_pgtables_bytes(mm) != before - TABLES * HOSTED_TABLE_LEAST)
		return "the empty tables are counted still";
	if (table_at(mm, AT + HALF) != other)
		return "another table went";
	/* Whoever still read it is done, and then it is free. */
	rcu_barrier();
	hosted_small_test();
	if (!host_has(middle))
		return "the host does not have the tables' memory back";
	for (at = AT + HALF; at < AT + 2 * HALF; at += PMD_SIZE)
		if (get_user(word, (unsigned long __user *)at) || word != at)
			return "a page of another table lost what it held";
	if (get_user(word, (unsigned long __user *)AT) || word)
		return "a page that was let go of does not read as zeros";
	if (put_user(AT, (unsigned long __user *)AT) ||
	    get_user(word, (unsigned long __user *)AT) || word != AT)
		return "a page that was let go of cannot be used again";
	return NULL;
}

static int __init table_test(void)
{
	struct mm_struct *mm = mm_alloc();
	const char *wrong = "no address space";

	if (mm) {
		kthread_use_mm(mm);
		wrong = tables(mm);
		kthread_unuse_mm(mm);
		mmput(mm);
	}
	pr_info("hosted_table: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "small page tables lay together, and empty ones went back while their process ran");
	return 0;
}
late_initcall_sync(table_test);
