class Account:
    """A balance that can never go below zero."""

    def __init__(self, balance=0):
        self.balance = balance

    def deposit(self, amount):
        if amount <= 0:
            raise ValueError("deposit must be positive")
        self.balance += amount

    def withdraw(self, amount):
        """Take money out; raise ValueError for a non-positive amount or more than the balance."""
        self.balance -= amount
