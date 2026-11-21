import { useState } from "react";
import { ChevronDown, ChevronRight, Cpu, Download, FolderOpen, Layers3, ListChecks, PackageOpen, Settings2 } from "lucide-react";
import "./LocalModelOnboarding.css";

type Props = {
  onDownloadModel: () => void;
  onChooseFolder: () => void;
  onInstallRuntime: () => void;
  onOpenStorage: () => void;
  importing?: boolean;
  error?: string | null;
};

/**
 * First-run state for an empty local GGUF library. These actions navigate to
 * the real MCC Explorer, storage picker and Local Runtime & Engines section.
 * It is not tied to the presence of llama.cpp: users can configure models first.
 */
export function LocalModelOnboarding({
  onDownloadModel, onChooseFolder, onInstallRuntime, onOpenStorage, importing = false, error,
}: Props) {
  const [advancedOpen, setAdvancedOpen] = useState(false);
  return (
    <div className="mcc-onboarding" data-mcc-local-onboarding>
      <div className="mcc-onboarding-scene" aria-hidden="true" />
      <div className="mcc-onboarding-inner">
        <div className="mcc-onboarding-brand" aria-hidden="true">
          <img className="mcc-onboarding-brand-layer mcc-onboarding-brand-layer-back" src="/code-dweller-cave-icon.png" alt="" draggable={false} />
          <img className="mcc-onboarding-brand-layer mcc-onboarding-brand-layer-middle" src="/code-dweller-cave-icon.png" alt="" draggable={false} />
          <img className="mcc-onboarding-brand-layer mcc-onboarding-brand-layer-front" src="/code-dweller-cave-icon.png" alt="" draggable={false} />
        </div>
        <h1>Get Started with Local Models</h1>
        <p className="mcc-onboarding-subtitle">
          Run open-weight models locally in Code Dweller. Choose how you’d like to set it up.
        </p>
        <div className="mcc-onboarding-choices">
          <button type="button" className="mcc-onboarding-choice mcc-onboarding-choice-primary" data-mcc-setup-download onClick={onDownloadModel}>
            <Download size={35} strokeWidth={2.4} className="mcc-onboarding-choice-icon mcc-onboarding-orange" />
            <span className="mcc-onboarding-choice-title">Download a Model <ChevronRight size={22} /></span>
            <span className="mcc-onboarding-choice-description">Opens Explorer to browse and download GGUF models from popular sources.</span>
            <span className="mcc-onboarding-recommended"><Download size={14} /> Recommended</span>
          </button>
          <button type="button" className="mcc-onboarding-choice" data-mcc-setup-folder onClick={onChooseFolder} disabled={importing}>
            <FolderOpen size={37} strokeWidth={2.2} className="mcc-onboarding-choice-icon mcc-onboarding-blue" />
            <span className="mcc-onboarding-choice-title">Choose a Model Folder <ChevronRight size={22} /></span>
            <span className="mcc-onboarding-choice-description">Scans an existing folder for GGUF models and adds them to your local library without copying files.</span>
            {importing && <span className="mcc-onboarding-working">Scanning folder…</span>}
          </button>
          <button type="button" className="mcc-onboarding-choice" data-mcc-setup-runtime onClick={onInstallRuntime}>
            <Cpu size={36} strokeWidth={2} className="mcc-onboarding-choice-icon mcc-onboarding-purple" />
            <span className="mcc-onboarding-choice-title">Install a Local Inference Runtime <ChevronRight size={22} /></span>
            <span className="mcc-onboarding-choice-description">Opens Integrations → Local Runtime &amp; Engines to install a runtime such as llama.cpp.</span>
            <span className="mcc-onboarding-runtime-link"><Settings2 size={14} /> Local Runtime &amp; Engines</span>
          </button>
        </div>
        {error && <p role="alert" className="mcc-onboarding-error">{error}</p>}
        <div className="mcc-onboarding-steps" aria-label="Local model setup steps">
          <div className="mcc-onboarding-steps-intro">
            <ListChecks size={27} />
            <span><strong>Setup Steps</strong><small>Get from zero to running a local model.</small></span>
          </div>
          <ol>
            <li><span className="mcc-onboarding-step-number mcc-onboarding-step-active">1</span><strong>Add a model</strong></li>
            <li className="mcc-onboarding-step-arrow">→</li>
            <li><span className="mcc-onboarding-step-number">2</span><span><strong>Install runtime</strong><small>(if needed)</small></span></li>
            <li className="mcc-onboarding-step-arrow">→</li>
            <li><span className="mcc-onboarding-step-number">3</span><strong>Load and run</strong></li>
          </ol>
        </div>
        <div className="mcc-onboarding-more">
          <button type="button" aria-expanded={advancedOpen} data-mcc-setup-more onClick={() => setAdvancedOpen(!advancedOpen)}>
            <ChevronDown size={19} className={advancedOpen ? "mcc-onboarding-rotated" : ""} />
            <span><strong>Already have everything set up?</strong><small>You can still add more models, change model folders, or manage runtimes in Explorer and Integrations.</small></span>
          </button>
          {advancedOpen && <div className="mcc-onboarding-more-links">
            <button type="button" onClick={onOpenStorage}><Layers3 size={15} /> Model Storage</button>
            <button type="button" onClick={onDownloadModel}><PackageOpen size={15} /> Model Explorer</button>
            <button type="button" onClick={onInstallRuntime}><Cpu size={15} /> Local Runtime &amp; Engines</button>
          </div>}
        </div>
      </div>
    </div>
  );
}
