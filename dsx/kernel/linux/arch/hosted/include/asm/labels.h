/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef __ASM_HOSTED_LABELS_H
#define __ASM_HOSTED_LABELS_H

#ifdef CONFIG_HOSTED_SELINUX_AND_APPARMOR
/* Before the kernel starts its security modules: SELinux and AppArmor may both be at work. */
void hosted_labels_start(void);
#else
static inline void hosted_labels_start(void)
{
}
#endif

#endif
