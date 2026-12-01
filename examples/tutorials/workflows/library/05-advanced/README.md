# Tutorial 05: Cron Scheduling

This example demonstrates how to use Cloacina's cron scheduling feature to automatically execute workflows on time-based triggers.

## Features Demonstrated

- Creating workflows with the macro system
- Setting up cron schedules programmatically
- Automatic workflow execution via cron triggers
- Multiple concurrent schedules
- Different cron expressions and timezones

## Running the Example

```bash
cd examples/tutorials/workflows/library/05-advanced
cargo run
```

## What You'll See

The example demonstrates three types of scheduled workflows. The demo runs
for 60 seconds, so the schedules fire every few seconds:

1. **Data Backup** (`*/30 * * * * *`, every 30 seconds) - Simulated backup process with different types
2. **Health Check** (`*/15 * * * * *`, every 15 seconds) - System monitoring with health status reporting
3. **Daily Report** (`*/10 * * * * *`, every 10 seconds) - Report generation with metrics

The cron expressions have six fields; the first is seconds.

## Configuration

The example uses SQLite for simplicity. In production, you would typically:

1. Use PostgreSQL for better performance and features
2. Set up actual cron schedules instead of manual execution
3. Implement proper error handling and alerting
4. Configure appropriate logging and monitoring

## Related Documentation

- [Tutorial 05: Cron Scheduling](/tutorials/05-cron-scheduling/)
- [Cron Scheduling API Reference](/reference/cron-scheduling/)
