// SPDX-License-Identifier: GPL-2.0-only

#include <drm/drm_drv.h>
#include <drm/drm_file.h>
#include <drm/drm_gem.h>
#include <drm/drm_ioctl.h>
#include <drm/drm_syncobj.h>
#include <drm/drm_vma_manager.h>
#include <linux/capability.h>
#include <linux/cdev.h>
#include <linux/compat.h>
#include <linux/dma-buf.h>
#include <linux/dma-fence-chain.h>
#include <linux/gfp.h>
#include <linux/mm.h>
#include <linux/mmap_lock.h>
#include <linux/module.h>
#include <linux/nospec.h>
#include <linux/pci.h>
#include <linux/poll.h>
#include <linux/pseudo_fs.h>
#include <linux/scatterlist.h>
#include <linux/sched/signal.h>
#include <linux/uaccess.h>
#include <linux/virtio_config.h>
#include <linux/wait.h>
#include <linux/workqueue.h>
#include <uapi/linux/magic.h>

#include "shim.h"

static const struct file_operations ftlproxy_fops = {
	.owner = THIS_MODULE,
	DRM_GEM_FOPS,
	.unlocked_ioctl = ftlproxy_unlocked_ioctl,
#ifdef CONFIG_COMPAT
	.compat_ioctl = ftlproxy_compat_ioctl,
#endif
};
MODULE_IMPORT_NS("DMA_BUF");

static const struct file_operations ftlproxy_character_fops = {
	.owner = THIS_MODULE,
	.open = ftlproxy_character_open,
	.release = ftlproxy_character_release,
	.unlocked_ioctl = ftlproxy_character_ioctl,
#ifdef CONFIG_COMPAT
	.compat_ioctl = ftlproxy_character_compat_ioctl,
#endif
	.mmap = ftlproxy_character_mmap,
	.poll = ftlproxy_character_poll,
};

const struct file_operations *ftlproxy_gem_fops(void)
{
	return &ftlproxy_fops;
}

void __user *ftlproxy_compat_ptr(compat_uptr_t uptr)
{
	return compat_ptr(uptr);
}

struct page *ftlproxy_alloc_chunk(unsigned int order)
{
	gfp_t gfp = GFP_KERNEL_ACCOUNT | __GFP_ZERO | __GFP_NOWARN | __GFP_RETRY_MAYFAIL;

	return alloc_pages(order ? gfp | __GFP_NORETRY : gfp, order);
}

unsigned int ftlproxy_max_order(void)
{
	return MAX_PAGE_ORDER;
}

bool ftlproxy_yield_killed(void)
{
	cond_resched();
	return fatal_signal_pending(current);
}

bool ftlproxy_access_ok(unsigned long addr, size_t len)
{
	return access_ok((void __user *)addr, len);
}

size_t ftlproxy_array_index_nospec(size_t index, size_t size)
{
	return array_index_nospec(index, size);
}

unsigned long ftlproxy_page_to_pfn(struct page *page)
{
	return page_to_pfn(page);
}

int ftlproxy_charge_pinned(struct mm_struct *mm, unsigned long pages)
{
	unsigned long limit = rlimit(RLIMIT_MEMLOCK) >> PAGE_SHIFT;

	if (atomic64_add_return(pages, &mm->pinned_vm) > limit && !capable(CAP_IPC_LOCK)) {
		atomic64_sub(pages, &mm->pinned_vm);
		return -ENOMEM;
	}
	return 0;
}

void ftlproxy_uncharge_pinned(struct mm_struct *mm, unsigned long pages)
{
	atomic64_sub(pages, &mm->pinned_vm);
}

void ftlproxy_sg_set_page(struct scatterlist *sg, struct page *page, unsigned int len,
			unsigned int offset)
{
	sg_set_page(sg, page, len, offset);
}

int ftlproxy_gem_mmap_pages(struct drm_gem_object *obj, struct vm_area_struct *vma)
{
	if (vma_is_cow_mapping(vma))
		return -EINVAL;
	vm_flags_set(vma, VM_MIXEDMAP | VM_DONTEXPAND | VM_DONTDUMP);
	vma->vm_page_prot = vm_get_page_prot(vma->vm_flags);
	return 0;
}

int ftlproxy_gem_mmap_frames(struct drm_gem_object *obj, struct vm_area_struct *vma)
{
	if (vma_is_cow_mapping(vma))
		return -EINVAL;
	vm_flags_set(vma, VM_PFNMAP | VM_IO | VM_DONTEXPAND | VM_DONTDUMP);
	vma->vm_page_prot = pgprot_writecombine(vm_get_page_prot(vma->vm_flags));
	return 0;
}

int ftlproxy_character_mmap_frames(struct vm_area_struct *vma, bool write_combined)
{
	pgprot_t prot;

	if (vma_is_cow_mapping(vma))
		return -EINVAL;
	vm_flags_set(vma, VM_PFNMAP | VM_IO | VM_DONTEXPAND | VM_DONTDUMP);
	prot = vm_get_page_prot(vma->vm_flags);
	vma->vm_page_prot = write_combined ? pgprot_writecombine(prot) : pgprot_noncached(prot);
	return 0;
}

void ftlproxy_character_mmap_read_only(struct vm_area_struct *vma, bool write_combined)
{
	pgprot_t prot;

	vm_flags_clear(vma, VM_WRITE | VM_MAYWRITE);
	prot = vm_get_page_prot(vma->vm_flags);
	vma->vm_page_prot = write_combined ? pgprot_writecombine(prot) : pgprot_noncached(prot);
}

unsigned long ftlproxy_gem_mmap_start(struct drm_gem_object *obj)
{
	return drm_vma_node_start(&obj->vma_node);
}

void ftlproxy_gem_unmap_user(struct drm_gem_object *obj)
{
	drm_vma_node_unmap(&obj->vma_node, obj->dev->anon_inode->i_mapping);
}

bool ftlproxy_gem_get_unless_zero(struct drm_gem_object *obj)
{
	return kref_get_unless_zero(&obj->refcount);
}

void ftlproxy_init_wait_queue(struct wait_queue_head *queue)
{
	init_waitqueue_head(queue);
}

int ftlproxy_wait_changed(struct wait_queue_head *queue, const u64 *count, u64 seen)
{
	return wait_event_killable(*queue, READ_ONCE(*count) != seen);
}

void ftlproxy_poll_wait(struct file *file, struct wait_queue_head *queue,
		       struct poll_table_struct *table)
{
	poll_wait(file, queue, table);
}

__poll_t ftlproxy_poll_data(void)
{
	return EPOLLIN | EPOLLPRI;
}

__poll_t ftlproxy_poll_error(void)
{
	return EPOLLERR;
}

void ftlproxy_wake_all(struct wait_queue_head *queue)
{
	wake_up_all(queue);
}

void ftlproxy_syncobj_put(struct drm_syncobj *syncobj)
{
	drm_syncobj_put(syncobj);
}

void ftlproxy_dma_fence_put(struct dma_fence *fence)
{
	dma_fence_put(fence);
}

struct dma_fence *ftlproxy_dma_fence_get(struct dma_fence *fence)
{
	return dma_fence_get(fence);
}

bool ftlproxy_dma_fence_is_signaled(struct dma_fence *fence)
{
	return dma_fence_is_signaled(fence);
}

void ftlproxy_dma_fence_signal(struct dma_fence *fence, int error)
{
	if (error)
		dma_fence_set_error(fence, error);
	dma_fence_signal(fence);
}

static void ftlproxy_proxy_free(struct rcu_head *rcu)
{
	kfree(container_of(rcu, struct dma_fence, rcu));
	module_put(THIS_MODULE);
}

void ftlproxy_proxy_release(struct dma_fence *fence)
{
	call_rcu(&fence->rcu, ftlproxy_proxy_free);
}

void ftlproxy_proxy_hold_module(void)
{
	__module_get(THIS_MODULE);
}

struct dma_fence *ftlproxy_dma_fence_chain_contained(struct dma_fence *fence)
{
	return dma_fence_chain_contained(fence);
}

struct drm_gem_object *ftlproxy_vma_object(unsigned long addr, const struct vm_operations_struct *ops,
					 u64 *offset)
{
	struct mm_struct *mm = current->mm;
	struct drm_gem_object *obj = NULL;
	struct vm_area_struct *vma;

	if (!mm)
		return NULL;
	mmap_read_lock(mm);
	vma = vma_lookup(mm, addr);
	if (vma && vma->vm_ops == ops) {
		obj = vma->vm_private_data;
		*offset = addr - vma->vm_start +
			  ((u64)(vma->vm_pgoff - drm_vma_node_start(&obj->vma_node)) << PAGE_SHIFT);
		drm_gem_object_get(obj);
	}
	mmap_read_unlock(mm);
	return obj;
}

struct dma_fence_chain *ftlproxy_dma_fence_chain_alloc(void)
{
	return dma_fence_chain_alloc();
}

void ftlproxy_dma_fence_chain_free(struct dma_fence_chain *chain)
{
	dma_fence_chain_free(chain);
}

struct workqueue_struct *ftlproxy_alloc_workqueue(const char *driver, const char *purpose)
{
	return alloc_workqueue("%s_%s", WQ_UNBOUND, 0, driver, purpose);
}

int ftlproxy_pci_domain_nr(struct pci_bus *bus)
{
	return pci_domain_nr(bus);
}

int ftlproxy_virtio_find_vqs(struct virtio_device *vdev, unsigned int nvqs, struct virtqueue *vqs[],
			   struct virtqueue_info vqs_info[])
{
	return virtio_find_vqs(vdev, nvqs, vqs, vqs_info, NULL);
}

void ftlproxy_virtio_device_ready(struct virtio_device *vdev)
{
	virtio_device_ready(vdev);
}

bool ftlproxy_virtio_get_shm_region(struct virtio_device *vdev, struct virtio_shm_region *region,
				  u8 id)
{
	return virtio_get_shm_region(vdev, region, id);
}

struct drm_gem_object *ftlproxy_dma_buf_object(struct dma_buf *dmabuf)
{
	struct drm_gem_object *obj;

	if (!dmabuf || dmabuf->owner != THIS_MODULE || !dmabuf->priv)
		return NULL;
	obj = dmabuf->priv;
	if (!ftlproxy_gem_get_unless_zero(obj))
		return NULL;
	return obj;
}

struct drm_file *ftlproxy_drm_file_of(struct file *file)
{
	if (!file || file->f_op != &ftlproxy_fops)
		return NULL;
	return file->private_data;
}

struct dma_fence *ftlproxy_syncobj_fence_get(struct drm_syncobj *syncobj)
{
	return drm_syncobj_fence_get(syncobj);
}

void *ftlproxy_character_file_of(struct file *file)
{
	if (file->f_op != &ftlproxy_character_fops)
		return NULL;
	return file->private_data;
}

void ftlproxy_character_init(struct cdev *cdev)
{
	cdev_init(cdev, &ftlproxy_character_fops);
	cdev->owner = THIS_MODULE;
}

static int ftlproxy_inodes_init_fs_context(struct fs_context *fc)
{
	return init_pseudo(fc, ANON_INODE_FS_MAGIC) ? 0 : -ENOMEM;
}

static struct file_system_type ftlproxy_inodes_type = {
	.name = "ftlproxy",
	.owner = THIS_MODULE,
	.init_fs_context = ftlproxy_inodes_init_fs_context,
	.kill_sb = kill_anon_super,
};

static struct vfsmount *ftlproxy_inodes_mount;
static int ftlproxy_inodes_pins;

struct inode *ftlproxy_inode_new(void)
{
	struct inode *inode;
	int pinned = simple_pin_fs(&ftlproxy_inodes_type, &ftlproxy_inodes_mount,
				   &ftlproxy_inodes_pins);

	if (pinned)
		return ERR_PTR(pinned);
	inode = alloc_anon_inode(ftlproxy_inodes_mount->mnt_sb);
	if (IS_ERR(inode))
		simple_release_fs(&ftlproxy_inodes_mount, &ftlproxy_inodes_pins);
	return inode;
}

void ftlproxy_inode_free(struct inode *inode)
{
	iput(inode);
	simple_release_fs(&ftlproxy_inodes_mount, &ftlproxy_inodes_pins);
}
