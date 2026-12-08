"""Baseline: softmax regression trained with cross-entropy by full-batch gradient descent."""
import numpy as np


def _softmax(z):
    z = z - z.max(axis=1, keepdims=True)
    e = np.exp(z)
    return e / e.sum(axis=1, keepdims=True)


class SoftmaxCE:
    def __init__(self, n_classes, lr=0.5, epochs=300, l2=1e-4, seed=0):
        self.c, self.lr, self.epochs, self.l2, self.seed = n_classes, lr, epochs, l2, seed

    def fit(self, x, y, x_val=None, y_val=None):
        rng = np.random.default_rng(self.seed)
        n, d = x.shape
        self.mu, self.sd = x.mean(0), x.std(0) + 1e-8
        xs = (x - self.mu) / self.sd
        self.w = rng.normal(scale=0.01, size=(d, self.c))
        self.b = np.zeros(self.c)
        onehot = np.eye(self.c)[y]
        for _ in range(self.epochs):
            p = _softmax(xs @ self.w + self.b)
            g = (p - onehot) / n
            self.w -= self.lr * (xs.T @ g + self.l2 * self.w)
            self.b -= self.lr * g.sum(0)
        return self

    def predict(self, x):
        return np.argmax(((x - self.mu) / self.sd) @ self.w + self.b, axis=1)


def build(n_classes, seed):
    return SoftmaxCE(n_classes, seed=seed)
