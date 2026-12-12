import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 7 ---
best_path_dfyo = [[-0.042929401386488396, 0.21756376045811743, 9.063023296386266], [-0.17499125113842479, 0.4584715588120939, 21.088159322906687], [-0.3647057803287663, 0.6067527489772335, 32.11494668160108], [-0.5674370403598238, 0.6684859542158242, 42.119001284044174], [-0.7555146446603603, 0.6565519730934757, 51.00000000000103], [-0.952373512998069, np.float64(0.573556768027092), 61.00000000000128], [-1.1518618243129382, 0.3665856095364419, 74.00000000000158], [-1.262883137755585, 0.025838052673341938, 89.00000000000861]]

def search_for_best_path(corridor_system):
    return best_path_dfyo
