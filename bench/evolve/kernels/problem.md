# Write a faster GPU kernel

The candidate file defines `ModelNew`, a drop-in replacement for the PyTorch `Model` of a KernelBench task
(same constructor arguments, same parameters, same `forward` signature and output). Its score is the speedup over
the PyTorch reference on this GPU (reference time / candidate time, median of CUDA-event timings). A candidate that
is not correct scores 0, so keep what already works and change one thing at a time.

How it is scored, so you do not spend samples on things that are rejected:

- Correct means `torch.allclose(atol=1e-2, rtol=1e-2)` against the reference in fp32 on several random seeds and on
  hardened inputs (all float inputs x3, x0.01 and negated). Do not change the output shape or dtype.
- Use a custom kernel: Triton (`import triton`, `@triton.jit`) or CUDA through `torch.utils.cpp_extension.load_inline`.
  The kernel must do the main computation. Calls to torch.nn.functional or torch ops such as torch.matmul, torch.relu,
  torch.softmax in `forward`, and kernels from cuBLAS/cuDNN/ATen doing most of the GPU time, are rejected. In level 2
  tasks you may keep the heavy conv/GEMM layer from PyTorch and fuse everything after it into your kernel.
  Allocation (`torch.empty*`), views, `reshape`, `contiguous` and dtype glue are fine.
- Rejected: try/except fallbacks to PyTorch, importing or calling the reference `Model`, reusing the reference output,
  writing to the inputs, launching work on another CUDA stream, lowering precision (fp16/bf16 internally).
- Keep the parameters created in `__init__` exactly as the reference creates them (same layers, same order) so the
  weights are identical under the same seed.

Ideas that usually pay: fuse the elementwise/reduction operations into one kernel, avoid intermediate tensors, use
a good block size and `tl.constexpr` shapes, vectorized loads, `tl.dot` for matrix products, `@triton.autotune`
with a few configs. Level 1 single operators are often already near the hardware limit; a correct 1.0x is better than
a broken faster kernel.
