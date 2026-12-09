(async () => {
  const failed = [];
  for (let i = 0; i < 240; i++) {
    const query = new URLSearchParams({proof: PROFILE_ID, failed: failed.join(",")});
    try {
      const result = await fetch("/echo?" + query, {method: "POST", cache: "no-store", signal: AbortSignal.timeout(800)});
      if (!result.ok) throw new Error("upstream failed");
    } catch {
      failed.push(Date.now());
      if (failed.length > 40) failed.shift();
    }
    await new Promise(resolve => setTimeout(resolve, 150));
  }
})();
