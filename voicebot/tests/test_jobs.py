"""Terminal jobs: output to a file, status, stop. Standard library only (run in CI)."""
import asyncio
import os
import shlex
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
import jobs
from jobs import Jobs, conversation_end_warning, shared_once  # noqa: E402


class JobsTest(unittest.TestCase):
    def test_long_job_warning_names_the_job_and_conversation_end(self):
        warning = conversation_end_warning(12).lower()
        self.assertIn("job 12", warning)
        self.assertIn("stopped", warning)
        self.assertIn("conversation ends", warning)
        self.assertIn("restarts after a service failure", warning)
        self.assertIn("cannot be resumed", warning)

    def test_quick_command_finishes_with_output_and_exit_code(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                jobs = Jobs(home)
                job = await jobs.start("echo hello-job; exit 3")
                await job.task
                self.assertEqual(job.exit_code, 3)
                self.assertIn("hello-job", job.output())
                self.assertTrue(job.log.endswith(f"{jobs.conversation_id}-job-1.log"))
                self.assertTrue(os.path.isfile(job.log))
                self.assertIn("finished with exit code 3", job.summary())
        asyncio.run(run())

    def test_cleanup_removes_only_this_conversations_logs(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                folder = Path(home, "jobs")
                folder.mkdir()
                sentinel = folder / "unrelated.log"
                sentinel.write_text("keep")
                first = Jobs(home, conversation_id="a" * 32)
                second = Jobs(home, conversation_id="b" * 32)
                first_job = await first.start("echo first")
                second_job = await second.start("echo second")
                await asyncio.gather(first_job.task, second_job.task)

                self.assertNotEqual(first_job.log, second_job.log)
                self.assertTrue(Path(first_job.log).exists())
                self.assertTrue(Path(second_job.log).exists())
                await first.cleanup()
                self.assertFalse(Path(first_job.log).exists())
                self.assertTrue(Path(second_job.log).exists())
                self.assertTrue(sentinel.exists())
                await second.cleanup()

        asyncio.run(run())

    def test_cleanup_stops_running_job_before_removing_its_log(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                jobs = Jobs(home, conversation_id="c" * 32)
                job = await jobs.start("sleep 30")
                self.assertTrue(Path(job.log).exists())

                await jobs.cleanup()

                self.assertFalse(Path(job.log).exists())
                self.assertIsNotNone(job.ended)

        asyncio.run(run())

    def test_slow_command_reports_running_and_can_be_stopped(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                jobs = Jobs(home)
                job = await jobs.start("echo started; sleep 30 | cat")
                for _ in range(300):  # a login shell can take a while to start on a busy machine
                    if "started" in job.output():
                        break
                    await asyncio.sleep(0.1)
                self.assertIn("still running", job.summary())
                self.assertIn("started", job.output())
                self.assertIs(jobs.get("1"), job)
                job.stop()
                await asyncio.wait_for(job.task, 15)  # the whole pipeline is gone
                self.assertNotEqual(job.exit_code, 0)
        asyncio.run(run())

    def test_stop_all_stops_running_jobs_quietly(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                jobs = Jobs(home)
                job = await jobs.start("sleep 30")
                self.assertEqual(jobs.stop_all(), [1])
                await asyncio.wait_for(job.task, 5)
                self.assertTrue(job.quiet)
        asyncio.run(run())

    def test_timeout_stops_the_job(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                job = await Jobs(home, timeout=0.5).start("sleep 30")
                await asyncio.wait_for(job.task, 5)
                self.assertIn("stopped after", job.output())
        asyncio.run(run())

    def test_noisy_job_log_is_capped_and_keeps_its_tail(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                script = 'import sys; sys.stdout.write("x" * 20000); sys.stdout.write("TAIL\\n")'
                command = shlex.join([sys.executable, "-c", script])
                with patch.object(jobs, "MAX_JOB_LOG_BYTES", 1024):
                    job = await Jobs(home).start(command)
                    await asyncio.wait_for(job.task, 5)
                self.assertLessEqual(os.path.getsize(job.log), 1024)
                self.assertTrue(Path(job.log).read_bytes().endswith(b"TAIL\n"))
        asyncio.run(run())

    def test_job_output_log_write_failure_is_reported(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                command = shlex.join([sys.executable, "-c", "print('JOB OUTPUT')"])
                with patch.object(jobs, "append_bounded", side_effect=PermissionError("denied")):
                    job = await Jobs(home).start(command)
                    await asyncio.wait_for(job.task, 5)
                return job.output(), job.exit_code

        output, exit_code = asyncio.run(run())
        self.assertEqual(exit_code, 0)
        self.assertIn("Could not save terminal output", output)

    def test_shell_completion_is_not_held_open_by_background_child_pipe(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                job = await Jobs(home, timeout=60).start("sleep 30 &")
                try:
                    done, _ = await asyncio.wait({job.task}, timeout=10)
                    self.assertIn(job.task, done, "exited shell job waits for background child's stdout EOF")
                    self.assertFalse(job._late_output_task.done(), "job completion waited for the late output drain")
                finally:
                    job.stop()
                    await asyncio.gather(job.task, return_exceptions=True)
        asyncio.run(run())

    def test_shell_exit_completes_job_while_process_wait_is_held_by_stdout(self):
        async def run():
            class PipeHeldProcess:
                def __init__(self):
                    self.pid = 2**30
                    self.returncode = None
                    self.stdout = asyncio.StreamReader()
                    self.exited = asyncio.get_running_loop().create_future()

                async def wait(self):
                    await self.exited
                    return self.returncode

            with tempfile.TemporaryDirectory() as home:
                proc = PipeHeldProcess()
                job = jobs.Job(1, "background child", proc, os.path.join(home, "job.log"), 1)

                async def shell_exits():
                    await asyncio.sleep(0.01)
                    proc.returncode = 0

                exit_task = asyncio.create_task(shell_exits())
                try:
                    done, _ = await asyncio.wait({job.task}, timeout=0.5)
                    self.assertIn(job.task, done, "shell exit must not wait for inherited stdout EOF")
                    self.assertEqual(job.exit_code, 0)
                finally:
                    proc.stdout.feed_eof()
                    if not proc.exited.done():
                        proc.exited.set_result(proc.returncode)
                    await asyncio.gather(job.task, exit_task, return_exceptions=True)
        asyncio.run(run())

    def test_shell_exit_closes_output_drain_when_background_child_keeps_pipe_open(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                job = await Jobs(home, timeout=60).start("sleep 60 &")
                try:
                    await asyncio.wait_for(job.task, 10)
                    self.assertTrue(
                        job._output_task.done(),
                        "completed shell leaves its inherited stdout drain task pending",
                    )
                finally:
                    job.stop()
                    await asyncio.gather(job.task, job._output_task, return_exceptions=True)
        asyncio.run(run())

    def test_shell_exit_keeps_capturing_late_background_child_output(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                job = await Jobs(home, timeout=60).start("printf shell; (sleep 0.4; printf late) &")
                try:
                    await asyncio.wait_for(job.task, 10)
                    await asyncio.sleep(0.55)
                    self.assertIn(b"late", Path(job.log).read_bytes())
                finally:
                    job.stop()
                    tasks = [job.task, job._output_task]
                    late_output_task = getattr(job, "_late_output_task", None)
                    if late_output_task is not None:
                        tasks.append(late_output_task)
                    await asyncio.gather(*tasks, return_exceptions=True)
        asyncio.run(run())

    def test_shell_exit_warns_while_background_output_is_pending(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                job = await Jobs(home, timeout=60).start("(sleep 20; printf late) &")
                try:
                    await asyncio.wait_for(job.task, 10)
                    return job.output()
                finally:
                    job.stop()
                    await asyncio.gather(
                        job.task,
                        job._output_task,
                        *(task for task in (job._late_output_task,) if task is not None),
                        return_exceptions=True,
                    )

        output = asyncio.run(run())
        self.assertIn("collection is still active", output)

    def test_shell_exit_releases_late_output_drain_and_pipe(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                job = await Jobs(home, timeout=60).start("sleep 60 &")
                try:
                    await asyncio.wait_for(job.task, 10)
                    late_output_task = job._late_output_task
                    self.assertIsNotNone(late_output_task)
                    await asyncio.wait({late_output_task}, timeout=10)
                    self.assertTrue(
                        late_output_task.done(),
                        "late output drain remains pending after its bounded capture window",
                    )
                    output_pipe = job.proc._transport.get_pipe_transport(1)
                    self.assertTrue(output_pipe.is_closing(), "inherited stdout pipe remains open")
                finally:
                    job.stop()
                    await asyncio.gather(
                        job.task,
                        job._output_task,
                        *(task for task in (job._late_output_task,) if task is not None),
                        return_exceptions=True,
                    )
        asyncio.run(run())

    def test_shell_exit_reports_output_cut_off_after_late_drain_window(self):
        async def run():
            with tempfile.TemporaryDirectory() as home:
                job = await Jobs(home, timeout=60).start("printf shell; sleep 60 &")
                try:
                    await asyncio.wait_for(job.task, 10)
                    await asyncio.sleep(jobs.OUTPUT_LATE_DRAIN_SECONDS + 0.1)
                    return job.output()
                finally:
                    job.stop()
                    await asyncio.gather(
                        job.task,
                        job._output_task,
                        *(task for task in (job._late_output_task,) if task is not None),
                        return_exceptions=True,
                    )

        self.assertIn("Could not save terminal output", asyncio.run(run()))

    def test_shared_cleanup_runs_once_and_every_caller_waits_for_it(self):
        async def run():
            steps = []

            async def drain():
                steps.append("start")
                await asyncio.sleep(0.05)
                steps.append("done")

            cleanup = shared_once(drain)
            shutdown = asyncio.create_task(cleanup())
            await asyncio.sleep(0)  # the shutdown caller starts the drain
            await cleanup()  # session close must wait for that same drain, not return early
            self.assertEqual(steps, ["start", "done"])
            await shutdown
            self.assertEqual(steps, ["start", "done"])

        asyncio.run(run())

    def test_cancelling_one_caller_does_not_cancel_the_shared_cleanup(self):
        async def run():
            finished = []

            async def drain():
                await asyncio.sleep(0.05)
                finished.append(True)

            cleanup = shared_once(drain)
            waiter = asyncio.create_task(cleanup())
            await asyncio.sleep(0)
            waiter.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await waiter
            await cleanup()
            self.assertEqual(finished, [True])

        asyncio.run(run())


if __name__ == "__main__":
    unittest.main()
