# SPDX-License-Identifier: Apache-2.0
require 'minitest/autorun'
require_relative 'release_workflow_lint'

class ReleaseWorkflowLintTest < Minitest::Test
  def workflow
    { 'on' => { 'workflow_dispatch' => nil }, 'permissions' => {}, 'jobs' => {
      'publish' => { 'if' => 'inputs.publish', 'environment' => 'release',
                     'permissions' => { 'id-token' => 'write' },
                     'steps' => [{ 'uses' => "actions/checkout@#{'a' * 40}" }] }
    } }
  end

  def check(doc)
    ReleaseWorkflowLint.check(doc, '.github/workflows/release.yml')
  end

  def test_rejects_old_distribution_paths
    {
      'gh release create v1' => 'forbidden GitHub release publishing',
      'gh release edit v1 --draft' => 'forbidden GitHub release publishing',
      'gh api repos/iokaio/munarium-lens/releases/123' => 'forbidden GitHub release publishing',
      'curl -X POST https://api.github.com/repos/example/project/releases' => 'forbidden GitHub release publishing',
      'curl --upload-file dist/payload.bin https://uploads.github.com/repos/example/project/releases/1/assets' => 'forbidden GitHub release publishing',
      'ghcr.io/example/image' => 'forbidden GHCR reference',
      'upload dist/lens.zip' => 'forbidden binary archive publishing',
      'publish artifacts/bin.tar.gz' => 'forbidden binary archive publishing',
      'aws s3 cp dist/binary.zip s3://example' => 'forbidden binary archive publishing',
      'curl -T dist/binary.tar https://example.invalid/' => 'forbidden binary archive publishing'
    }.each do |command, message|
      doc = workflow
      doc['jobs']['publish']['steps'] << { 'run' => command }
      assert_includes check(doc), ".github/workflows/release.yml: #{message}", command
    end
    %w[dist/binary.zip dist/lens.tar dist/output.tgz].each do |path|
      doc = workflow
      doc['jobs']['publish']['steps'] << { 'uses' => "actions/upload-artifact@#{'a' * 40}", 'with' => { 'path' => path } }
      assert_includes check(doc), '.github/workflows/release.yml: forbidden binary archive publishing', path
    end
    doc = workflow
    doc['jobs']['publish']['permissions']['contents'] = 'write'
    assert_includes check(doc), '.github/workflows/release.yml: publish must not request contents write'
  end

  def test_docker_push_is_not_binary_archive_publishing
    doc = workflow
    doc['jobs']['publish']['steps'] << { 'run' => 'docker push docker.io/example/image:build.tar' }
    assert_empty check(doc)
    doc['jobs']['publish']['steps'][1]['run'] = 'curl https://api.github.com/repos/example/project/releases'
    assert_empty check(doc)
  end

  def test_rejects_packages_permission
    doc = workflow
    doc['jobs']['publish']['permissions']['packages'] = 'read'
    refute_empty check(doc)
  end

  def test_accepts_publish_guard_and_pin
    assert_empty check(workflow)
  end

  def test_rejects_inherited_permissions
    doc = workflow
    doc['permissions'] = { 'id-token' => 'write' }
    refute_empty check(doc)
  end

  def test_rejects_forbidden_triggers
    %w[pull_request pull_request_target workflow_run issue_comment push].each do |trigger|
      doc = workflow
      doc['on'][trigger] = nil
      refute_empty check(doc), trigger
    end
  end

  def test_rejects_missing_or_bypassable_guard
    [nil, 'always()', 'inputs.publish || true'].each do |condition|
      doc = workflow
      doc['jobs']['publish']['if'] = condition
      refute_empty check(doc)
    end
  end

  def test_rejects_unpinned_action_and_reusable_workflow
    doc = workflow
    doc['jobs']['publish']['steps'][0]['uses'] = 'actions/checkout@v4'
    doc['jobs']['other'] = { 'uses' => 'example/repo/.github/workflows/a.yml@main' }
    assert_equal 2, check(doc).size
  end

  def test_environment_and_oidc_each_require_guard
    %w[environment permissions].each do |key|
      doc = workflow
      doc['jobs']['publish'].delete(key)
      doc['jobs']['publish'].delete('if')
      refute_empty check(doc)
    end
  end

  def test_any_write_permission_needs_environment_and_publish_guard
    %w[contents packages attestations id-token].each do |permission|
      doc = workflow
      doc['jobs']['unsafe'] = { 'permissions' => { permission => 'write' }, 'steps' => [] }
      refute_empty check(doc), permission
    end
    doc = workflow
    doc['jobs']['unsafe'] = { 'permissions' => 'write-all', 'steps' => [] }
    refute_empty check(doc)
  end

  def test_nonstandard_secret_needs_environment_and_publish_guard
    doc = workflow
    doc['jobs']['unsafe'] = { 'steps' => [{ 'env' => { 'KEY' => '${{ secrets.OTHER }}' } }] }
    refute_empty check(doc)
    doc['jobs']['unsafe']['steps'][0]['env']['KEY'] = '${{ secrets.GITHUB_TOKEN }}'
    assert_empty check(doc)
    doc['jobs']['unsafe']['steps'][0]['env']['KEY'] = "${{ secrets['OTHER'] }}"
    refute_empty check(doc)
    doc['jobs']['unsafe']['steps'][0]['env']['KEY'] = "${{ secrets[inputs.name] }}"
    refute_empty check(doc)
  end

  def test_dockerhub_secret_is_release_guarded
    doc = workflow
    doc['jobs']['unsafe'] = { 'steps' => [{ 'env' => { 'TOKEN' => '${{ secrets.DOCKERHUB_TOKEN }}' } }] }
    refute_empty check(doc)
    doc['jobs']['unsafe']['if'] = 'inputs.publish'
    doc['jobs']['unsafe']['environment'] = 'release'
    assert_empty check(doc)
  end

  def test_privileged_job_needs_release_environment
    doc = workflow
    doc['jobs']['publish']['environment'] = 'other'
    refute_empty check(doc)
  end

  def test_plan_rejects_packages_even_when_read_only
    doc = workflow
    doc['jobs']['plan'] = { 'permissions' => { 'contents' => 'read', 'packages' => 'read' },
                            'steps' => [{ 'env' => { 'GH_TOKEN' => '${{ github.token }}' } }] }
    refute_empty check(doc)
  end

  def test_release_plan_requires_step_scoped_github_token
    doc = workflow
    doc['jobs']['plan'] = { 'permissions' => { 'checks' => 'read' }, 'steps' => [
      { 'run' => 'python3 scripts/release_plan.py', 'env' => { 'GITHUB_TOKEN' => '${{ github.token }}' } }
    ] }
    assert_empty check(doc)
    doc['jobs']['plan']['steps'][0]['env'].delete('GITHUB_TOKEN')
    assert check(doc).any? { |error| error.include?('step-scoped GITHUB_TOKEN') }
    doc['jobs']['plan']['env'] = { 'GITHUB_TOKEN' => '${{ github.token }}' }
    assert check(doc).any? { |error| error.include?('step-scoped GITHUB_TOKEN') }
  end

  def test_reconciled_workflow_uses_read_only_plan_and_anonymous_pull_checks
    doc = YAML.safe_load_file('.github/workflows/release.yml', aliases: false)
    plan = doc['jobs']['plan']
    refute plan['permissions'].key?('packages')
    assert_equal 'read', plan['permissions']['checks']
    source_step = plan['steps'].find { |step| step['run'] == 'python3 scripts/release_plan.py' }
    assert_equal '${{ github.token }}', source_step['env']['GITHUB_TOKEN']
    assert plan['steps'].any? { |step| step['name'] == 'Check Docker Hub tag availability' }
    refute_match(/docker\s+login/, ReleaseWorkflowLint.strings(plan).join(' '))
    job = doc['jobs']['verify-pulled']
    combined = ReleaseWorkflowLint.strings(job).join(' ')
    refute_match(/docker\s+login|GH_TOKEN|github\.token|secrets\./i, combined)
    assert_match(/verify-attestation/, combined)
  end

  def test_guard_can_be_conjoined_but_not_bypassed
    doc = workflow
    doc['jobs']['publish']['if'] = "inputs.publish && github.ref == 'refs/heads/main'"
    assert_empty check(doc)
    doc['jobs']['publish']['if'] = 'inputs.publish || true'
    refute_empty check(doc)
  end

  def test_rejects_untrusted_expressions_in_run_and_with
    ['inputs.version', "inputs['version']", 'github.event.issue.title', "github['event']", 'toJSON(github)', 'secrets.DOCKERHUB_TOKEN', 'vars.DOCKERHUB_USERNAME'].each do |expression|
      %w[run with].each do |field|
        doc = workflow
        value = "value ${{ #{expression} }}"
        doc['jobs']['publish']['steps'] << { field => field == 'with' ? { 'key' => value } : value }
        refute_empty check(doc), "#{field}: #{expression}"
      end
    end
  end
end
