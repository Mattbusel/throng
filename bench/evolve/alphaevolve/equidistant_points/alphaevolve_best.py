import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize
minimize = optimize.minimize


# --- notebook cell 7 ---
myarr4     = [(np.float64(0.9229580674756486), np.float64(-0.4855261796173603)), (np.float64(0.8192371898636124), np.float64(-0.07826821032617266)), (np.float64(0.6783742458339437), np.float64(0.46665981257104183)), (np.float64(0.5711418811305328), np.float64(0.8726439928232128)), (np.float64(0.33833746035494533), np.float64(1.2220174184565895)), (np.float64(-0.04131090577439885), np.float64(1.042006158079815)), (np.float64(-0.3417762245842307), np.float64(0.7486557900309958)), (np.float64(-0.7431246689818207), np.float64(0.3540554829028856)), (np.float64(-1.0413324490428146), np.float64(0.058391976313665994)), (np.float64(-1.2275757011419848), np.float64(-0.31784511067698806)), (np.float64(-0.8816243638252462), np.float64(-0.5568373089371434)), (np.float64(-0.47757130220639626), np.float64(-0.6704877826221148)), (np.float64(0.0651308255733137), np.float64(-0.8206152763337967)), (np.float64(0.4701143100190053), np.float64(-0.9308638333069843)), (np.float64(0.8890216353058906), np.float64(-0.9039869293576459))]

def search_for_best_polygon(num_vertex=None):
    return myarr4
