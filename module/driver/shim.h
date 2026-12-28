/* SPDX-License-Identifier: GPL-2.0-only */

#ifndef FTLPROXY_SHIM_H
#define FTLPROXY_SHIM_H

struct cdev;
struct dma_buf;
struct dma_fence;
struct dma_fence_chain;
struct drm_file;
struct drm_gem_object;
struct drm_syncobj;
struct file;
struct file_operations;
struct inode;
struct mm_struct;
struct page;
struct pci_bus;
struct poll_table_struct;
struct scatterlist;
struct virtio_device;
struct virtio_shm_region;
struct virtqueue;
struct virtqueue_info;
struct vm_area_struct;
struct vm_operations_struct;
struct wait_queue_head;
struct workqueue_struct;

const struct file_operations *ftlproxy_gem_fops(void);
long ftlproxy_unlocked_ioctl(struct file *file, unsigned int cmd, unsigned long arg);
#ifdef CONFIG_COMPAT
long ftlproxy_compat_ioctl(struct file *file, unsigned int cmd, unsigned long arg);
#endif
void ftlproxy_character_init(struct cdev *cdev);
void *ftlproxy_character_file_of(struct file *file);
struct inode *ftlproxy_inode_new(void);
void ftlproxy_inode_free(struct inode *inode);
int ftlproxy_character_open(struct inode *inode, struct file *file);
int ftlproxy_character_release(struct inode *inode, struct file *file);
long ftlproxy_character_ioctl(struct file *file, unsigned int cmd, unsigned long arg);
int ftlproxy_character_mmap(struct file *file, struct vm_area_struct *vma);
int ftlproxy_character_mmap_frames(struct vm_area_struct *vma, bool write_combined);
void ftlproxy_character_mmap_read_only(struct vm_area_struct *vma, bool write_combined);
__poll_t ftlproxy_character_poll(struct file *file, struct poll_table_struct *table);
#ifdef CONFIG_COMPAT
long ftlproxy_character_compat_ioctl(struct file *file, unsigned int cmd, unsigned long arg);
#endif
void __user *ftlproxy_compat_ptr(compat_uptr_t uptr);
struct page *ftlproxy_alloc_chunk(unsigned int order);
unsigned int ftlproxy_max_order(void);
bool ftlproxy_yield_killed(void);
bool ftlproxy_access_ok(unsigned long addr, size_t len);
size_t ftlproxy_array_index_nospec(size_t index, size_t size);
unsigned long ftlproxy_page_to_pfn(struct page *page);
int ftlproxy_charge_pinned(struct mm_struct *mm, unsigned long pages);
void ftlproxy_uncharge_pinned(struct mm_struct *mm, unsigned long pages);
void ftlproxy_sg_set_page(struct scatterlist *sg, struct page *page, unsigned int len,
			unsigned int offset);
int ftlproxy_gem_mmap_pages(struct drm_gem_object *obj, struct vm_area_struct *vma);
int ftlproxy_gem_mmap_frames(struct drm_gem_object *obj, struct vm_area_struct *vma);
unsigned long ftlproxy_gem_mmap_start(struct drm_gem_object *obj);
void ftlproxy_gem_unmap_user(struct drm_gem_object *obj);
bool ftlproxy_gem_get_unless_zero(struct drm_gem_object *obj);
void ftlproxy_init_wait_queue(struct wait_queue_head *queue);
int ftlproxy_wait_changed(struct wait_queue_head *queue, const u64 *count, u64 seen);
void ftlproxy_poll_wait(struct file *file, struct wait_queue_head *queue,
		       struct poll_table_struct *table);
__poll_t ftlproxy_poll_data(void);
__poll_t ftlproxy_poll_error(void);
void ftlproxy_wake_all(struct wait_queue_head *queue);
void ftlproxy_syncobj_put(struct drm_syncobj *syncobj);
void ftlproxy_dma_fence_put(struct dma_fence *fence);
struct dma_fence *ftlproxy_dma_fence_get(struct dma_fence *fence);
bool ftlproxy_dma_fence_is_signaled(struct dma_fence *fence);
void ftlproxy_dma_fence_signal(struct dma_fence *fence, int error);
struct dma_fence *ftlproxy_dma_fence_chain_contained(struct dma_fence *fence);
void ftlproxy_proxy_release(struct dma_fence *fence);
void ftlproxy_proxy_hold_module(void);
struct drm_gem_object *ftlproxy_vma_object(unsigned long addr, const struct vm_operations_struct *ops,
					 u64 *offset);
struct dma_fence_chain *ftlproxy_dma_fence_chain_alloc(void);
void ftlproxy_dma_fence_chain_free(struct dma_fence_chain *chain);
struct workqueue_struct *ftlproxy_alloc_workqueue(const char *driver, const char *purpose);
int ftlproxy_pci_domain_nr(struct pci_bus *bus);
int ftlproxy_virtio_find_vqs(struct virtio_device *vdev, unsigned int nvqs, struct virtqueue *vqs[],
			   struct virtqueue_info vqs_info[]);
void ftlproxy_virtio_device_ready(struct virtio_device *vdev);
bool ftlproxy_virtio_get_shm_region(struct virtio_device *vdev, struct virtio_shm_region *region,
				  u8 id);
struct drm_gem_object *ftlproxy_dma_buf_object(struct dma_buf *dmabuf);
struct drm_file *ftlproxy_drm_file_of(struct file *file);
struct dma_fence *ftlproxy_syncobj_fence_get(struct drm_syncobj *syncobj);

#endif
