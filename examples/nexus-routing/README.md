# Is Nexus routing worth it?

75 live requests: 5 Python tasks, 3 attempts each, with the Nexus router (`auto`) and four fixed Fireworks models. Palinex ran every answer against unit tests. `results.json` has one row per request, with the model that answered and the cost that Fireworks reported.

## Repeat it

1. Start `palinex` and open **Compare models**. Paste a Fireworks API key if it asks for one.
2. Keep **Python coding tests**. Add the models to compare to `auto`.
3. Under **Advanced settings**, set 3 attempts per task.
4. Choose **Run test** and allow local execution. The tests run generated Python code on your computer.
5. The result lists passes, cost, time and the models that `auto` chose.

Python 3 is required. Results change between runs, because models do not always answer the same way.
