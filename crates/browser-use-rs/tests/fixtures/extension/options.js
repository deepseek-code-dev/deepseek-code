document.getElementById('restore').addEventListener('change', async (event) => {
  const names = [];
  for (const file of event.target.files) names.push(file.name + ':' + (await file.text()).trim());
  document.getElementById('out').textContent = names.length ? names.join(',') : 'none';
});
