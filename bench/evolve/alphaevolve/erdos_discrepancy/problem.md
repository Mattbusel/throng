# Erdos discrepancy problem (C = 2)

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_long_low_discrepancy_sequence()` returning a list of +1/-1.

It is run by `evaluator.py` in a child process with a 60 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

The Erdős Discrepancy Problem (C=2)

Act as an expert in number theory and combinatorial mathematics, to solve a
specific instance of the Erdős discrepancy problem. The problem asks whether
for any infinite $\pm 1$-sequence $(x_1, x_2, \ldots)$ and any integer $C$,
there exist integers $k$ and $d$ such that $|\sum_(i=1)^k x_(i \cdot d)| > C$.

We are focusing on the case where $C=2$. Your task is to find a $\pm 1$-sequence
that has a discrepancy of at most 2 for as long as possible. The discrepancy of
a sequence $(x_1, x_2, \ldots, x_n)$ is defined as the maximum absolute value of
the sum of any subsequence of the form $(x_d, x_(2d), \ldots, x_(kd))$ where $d$
is a positive integer and $kd \leq n$.

Your task is to produce a search function that generates $\pm 1$-sequences
(sequences where each element is either 1 or -1) and tries to find long
sequences that maintain a discrepancy of at most 2.

You will be evaluated based on the length of the longest initial subsequence
that has a discrepancy of 2. The scoring function will reward longer initial
sequences with discrepancy 2. If a sequence exceeds a discrepancy of 2 at a
certain length, the score will be approximately that length, with a small
penalty based on how much the discrepancy exceeds 2 at the next element.

The scoring function you will use is as follows:

def calculate_discrepancy_score(sequence: List[int]) -> float:
    """Calculates a score based on the length of the initial discrepancy 2
    subsequence."""
    if not sequence:
        return 0.0
    tuple_sequence = tuple(sequence)
    for length in range(1, len(tuple_sequence) + 1):
        initial_subsequence = tuple_sequence[:length]
        discrepancy = calculate_discrepancy(initial_subsequence)
        if discrepancy > 2:
            # We went too far, the discrepancy increased at this length
            return float(length - 1) + 1.0 / (
                calculate_discrepancy(tuple_sequence[:length]) + 1e-9)
    # If the entire sequence has discrepancy <= 2
    return float(len(tuple_sequence))

You may code up any search method you want, and you are allowed to call the
calculate_discrepancy_score() and calculate_discrepancy() functions as many
times as you want. You want the score it gives you to be as high as possible!

Your task is to write a search function that searches for the best
$\pm 1$-sequence.
Your function will have 1000 seconds to run, and after that, it has to have
returned the best construction it found. The maximum length of the sequence you
should aim for is around 1124.

Extremely important hint by Terence Tao: try functions which are multiplicative, or approximately multiplicative. Since our arrays are indexed from zero, this means we want our construction to satisfy best_sequence[a]best_sequence[b]=best_sequence[ab] for all a, b.

A couple more hints Terence Tao told us, that could help you:

Near-Multiplicativity: The sequences that almost provide counterexamples (like modified Dirichlet characters $\tilde(\chi)$) are often completely multiplicative ($f(mn)=f(m)f(n)$) or close to it. Consider exploring sequences that have some multiplicative structure. For instance, try defining $f(p)$ for primes $p$ and extending it multiplicatively, perhaps with specific choices for $f(p)$ when $p$ divides a small number $q$ (e.g., $f(3)=+1$ in the $\tilde(\chi)_3$ example).
Relation to Characters: Functions related to Dirichlet characters $\chi \pmod q$ (functions that are periodic modulo $q$ and multiplicative) are known to have low discrepancy (if zeros are handled). Explore sequences that mimic the structure of $\chi(n)$ for small $q$ (like $q=3, 4, \dots$), potentially by setting $f(n) = \chi(n)$ when $\chi(n) \neq 0$ and $f(n) = \pm 1$ when $\chi(n) = 0$.
Avoid Strong "Pretension": While structures related to characters are good starting points, the analysis suggests true counterexamples (if they existed) or very long low-discrepancy sequences might need to avoid looking too much like a simple character $\chi(n)$ or a modulated character $\chi(n)n^(it)$. This hints that the optimal sequence might possess a more complex structure than simple periodicity or multiplicativity.
Consider structures related to Walsh functions or other Fourier-analytic concepts on the Boolean hypercube. For example, sequences that try to "cancel out" correlations measured by low-degree Walsh functions might have low discrepancy.
Random Multiplicative Model: Instead of deterministic structures like characters, consider sequences built like random multiplicative functions. Here's a simple model: assign $x_p = \pm 1$ independently and randomly for each prime p, and then define $x_n = \prod x_p^(a_i)$ for $n = \prod p_i^(a_i)$. While a purely random sequence is unlikely to work perfectly, FunSearch could explore mutations or variations starting from this random multiplicative framework, potentially finding non-obvious structures with good cancellation properties.
The previously found best sequence is in the "low_discrepancy_sequence_iqhd" global variable, which you can access in your code and use it, it's probably a good idea to start your search from this sequence.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/erdos_discrepancy_problem` (Apache-2.0).
