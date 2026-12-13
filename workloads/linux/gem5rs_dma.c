#include <linux/completion.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/of_address.h>
#include <linux/platform_device.h>

#include "gem5rs_dma_abi.h"

struct mover {
	void __iomem *regs;
	struct completion finished;
	u64 status;
};

static irqreturn_t mover_irq(int irq, void *data)
{
	struct mover *mover = data;

	mover->status = readq(mover->regs + MOVER_STATUS);
	writeq(MOVER_ACKNOWLEDGE, mover->regs + MOVER_COMMAND);
	complete(&mover->finished);
	return IRQ_HANDLED;
}

static int mover_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct device_node *pool;
	struct resource shared;
	struct mover *mover;
	void __iomem *buffer;
	int irq, ret;
	const u64 pattern = 0x1122334455667788ULL;
	const size_t bytes = 256;

	mover = devm_kzalloc(dev, sizeof(*mover), GFP_KERNEL);
	if (!mover)
		return -ENOMEM;
	mover->regs = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(mover->regs))
		return PTR_ERR(mover->regs);

	pool = of_parse_phandle(dev->of_node, "memory-region", 0);
	if (!pool)
		return -EINVAL;
	ret = of_address_to_resource(pool, 0, &shared);
	if (!of_property_read_bool(pool, "no-map"))
		ret = -EINVAL;
	of_node_put(pool);
	if (ret || resource_size(&shared) < 2 * bytes)
		return -EINVAL;
	buffer = devm_ioremap(dev, shared.start, 2 * bytes);
	if (!buffer)
		return -ENOMEM;

	init_completion(&mover->finished);
	irq = platform_get_irq(pdev, 0);
	if (irq < 0)
		return irq;
	ret = devm_request_irq(dev, irq, mover_irq, 0, dev_name(dev), mover);
	if (ret)
		return ret;

	for (size_t i = 0; i < bytes; i += sizeof(pattern)) {
		writeq(pattern ^ i, buffer + i);
		writeq(0, buffer + bytes + i);
	}
	writeq(shared.start, mover->regs + MOVER_SOURCE);
	writeq(shared.start + bytes, mover->regs + MOVER_DESTINATION);
	writeq(bytes, mover->regs + MOVER_LENGTH);
	wmb();
	writeq(MOVER_START, mover->regs + MOVER_COMMAND);
	if (!wait_for_completion_timeout(&mover->finished, HZ)) {
		writeq(MOVER_RESET, mover->regs + MOVER_COMMAND);
		return dev_err_probe(dev, -ETIMEDOUT, "DMA interrupt timeout\n");
	}
	if (mover->status != MOVER_DONE)
		return dev_err_probe(dev, -EIO, "DMA status %llu\n", mover->status);
	rmb();
	for (size_t i = 0; i < bytes; i += sizeof(pattern))
		if (readq(buffer + bytes + i) != (pattern ^ i))
			return dev_err_probe(dev, -EIO, "DMA mismatch at %zu\n", i);

	pr_info("P6-DMA: PASS\n");
	return 0;
}

static const struct of_device_id mover_ids[] = {
	{ .compatible = "gem5rs,memory-mover" },
	{}
};

static struct platform_driver mover_driver = {
	.probe = mover_probe,
	.driver = {
		.name = "gem5rs-dma-test",
		.of_match_table = mover_ids,
	},
};

builtin_platform_driver(mover_driver);
