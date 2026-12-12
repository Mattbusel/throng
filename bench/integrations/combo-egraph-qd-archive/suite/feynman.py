"""Feynman-lecture physics laws (public textbook formulas, written out here;
no SRBench or AI-Feynman files are used). Each entry: id, [(var, lo, hi)], formula."""
import math

EQS = [
    ("I.6.2",   [("theta", 0.5, 3), ("sigma", 1, 3)], "exp(-(theta/sigma)**2/2)/(sqrt(2*pi)*sigma)"),
    ("I.8.14",  [("x1", 1, 5), ("x2", 1, 5), ("y1", 1, 5), ("y2", 1, 5)], "sqrt((x2-x1)**2+(y2-y1)**2)"),
    ("I.10.7",  [("m0", 1, 5), ("v", 1, 2), ("c", 3, 10)], "m0/sqrt(1-v**2/c**2)"),
    ("I.12.1",  [("mu", 1, 5), ("Nn", 1, 5)], "mu*Nn"),
    ("I.12.2",  [("q1", 1, 5), ("q2", 1, 5), ("eps", 1, 5), ("r", 1, 5)], "q1*q2/(4*pi*eps*r**2)"),
    ("I.12.11", [("q", 1, 5), ("Ef", 1, 5), ("B", 1, 5), ("v", 1, 5), ("theta", 1, 5)], "q*(Ef+B*v*sin(theta))"),
    ("I.13.4",  [("m", 1, 5), ("v", 1, 5), ("u", 1, 5), ("w", 1, 5)], "0.5*m*(v**2+u**2+w**2)"),
    ("I.14.3",  [("m", 1, 5), ("g", 1, 5), ("z", 1, 5)], "m*g*z"),
    ("I.14.4",  [("k", 1, 5), ("x", 1, 5)], "k*x**2/2"),
    ("I.15.3x", [("x", 5, 10), ("u", 1, 2), ("t", 1, 5), ("c", 3, 20)], "(x-u*t)/sqrt(1-u**2/c**2)"),
    ("I.18.4",  [("m1", 1, 5), ("m2", 1, 5), ("r1", 1, 5), ("r2", 1, 5)], "(m1*r1+m2*r2)/(m1+m2)"),
    ("I.25.13", [("q", 1, 5), ("C", 1, 5)], "q/C"),
    ("I.27.6",  [("d1", 1, 5), ("d2", 1, 5), ("n", 1, 5)], "1/(1/d1+n/d2)"),
    ("I.29.4",  [("omega", 1, 10), ("c", 1, 10)], "omega/c"),
    ("I.30.3",  [("I0", 1, 5), ("n", 1, 4), ("theta", 1, 3)], "I0*sin(n*theta/2)**2/sin(theta/2)**2"),
    ("I.34.27", [("h", 1, 5), ("omega", 1, 5)], "h*omega/(2*pi)"),
    ("I.37.4",  [("I1", 1, 5), ("I2", 1, 5), ("delta", 1, 5)], "I1+I2+2*sqrt(I1*I2)*cos(delta)"),
    ("I.39.1",  [("pr", 1, 5), ("V", 1, 5)], "1.5*pr*V"),
    ("I.40.1",  [("n0", 1, 5), ("m", 1, 2), ("g", 1, 2), ("x", 1, 2), ("kb", 1, 5), ("T", 1, 5)], "n0*exp(-m*g*x/(kb*T))"),
    ("I.43.31", [("mob", 1, 5), ("kb", 1, 5), ("T", 1, 5)], "mob*kb*T"),
    ("II.3.24", [("P", 1, 5), ("r", 1, 5)], "P/(4*pi*r**2)"),
    ("II.4.23", [("q", 1, 5), ("eps", 1, 5), ("r", 1, 5)], "q/(4*pi*eps*r)"),
    ("II.11.3", [("q", 1, 5), ("Ef", 1, 5), ("m", 1, 5), ("w0", 3, 5), ("w", 1, 2)], "q*Ef/(m*(w0**2-w**2))"),
    ("II.34.2a", [("q", 1, 5), ("v", 1, 5), ("r", 1, 5)], "q*v/(2*pi*r)"),
    ("III.4.32", [("h", 1, 3), ("w", 1, 3), ("kb", 1, 3), ("T", 1, 5)], "1/(exp(h*w/(kb*T))-1)"),
    ("III.15.12", [("U", 1, 5), ("k", 1, 5), ("d", 1, 5)], "2*U*(1-cos(k*d))"),
]

ENV = {k: getattr(math, k) for k in ("exp", "sqrt", "sin", "cos", "log", "pi")}


def func(formula, names):
    code = compile(formula, "<eq>", "eval")
    return lambda *a: eval(code, {"__builtins__": {}}, {**ENV, **dict(zip(names, a))})


def points(spec, formula, n, seed):
    import random
    rnd = random.Random(seed)
    f = func(formula, [v for v, _, _ in spec])
    out = []
    while len(out) < n:
        xs = [rnd.uniform(lo, hi) for _, lo, hi in spec]
        try:
            y = f(*xs)
        except (ValueError, ZeroDivisionError, OverflowError):
            continue
        if isinstance(y, float) and math.isfinite(y):
            out.append(xs + [y])
    return out
