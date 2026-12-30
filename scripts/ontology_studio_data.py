#!/usr/bin/env python3
"""Generates the bundled data of the Ontology Studio (``site/demo/ontology/data``): two
overlapping disease and anatomy ontologies (a clinic's classification and a research registry's),
their reference alignment, deliberate modelling errors, case reports and SHACL shapes.

Everything is synthetic: the concept inventory below was written for this demo (common medical
terms, no third-party ontology data), and the variation between the two ontologies — labels,
spelling, synonyms, identifiers, structure — comes from a seeded generator. The script uses the
standard library only and its own pseudo-random generator (SplitMix64), so a seed gives the same
bytes on every platform and Python version.

    python scripts/ontology_studio_data.py                 # writes site/demo/ontology/data
    python scripts/ontology_studio_data.py --seed 3 --out build/studio-3
    python scripts/ontology_studio_data.py --check         # the committed bundle is up to date
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "site" / "demo" / "ontology" / "data"
GENERATOR_VERSION = 2
DEFAULT_SEED = 7
DEFAULT_CASES = 160

CLINIC = "http://clinic.example/onto#"
REGISTRY = "http://registry.example/rd/"
CASE = "http://cases.example/ns#"
CASES = "http://cases.example/case/"
PATIENTS = "http://cases.example/patient/"
SHAPE = "http://cases.example/shapes#"
RDF = "http://www.w3.org/1999/02/22-rdf-syntax-ns#"
RDFS = "http://www.w3.org/2000/01/rdf-schema#"
OWL = "http://www.w3.org/2002/07/owl#"
XSD = "http://www.w3.org/2001/XMLSchema#"
SKOS = "http://www.w3.org/2004/02/skos/core#"
OBO = "http://www.geneontology.org/formats/oboInOwl#"
SH = "http://www.w3.org/ns/shacl#"
PREFIXES = {
    "clinic": CLINIC,
    "rd": REGISTRY,
    "case": CASE,
    "c": CASES,
    "pt": PATIENTS,
    "shape": SHAPE,
    "rdf": RDF,
    "rdfs": RDFS,
    "owl": OWL,
    "xsd": XSD,
    "skos": SKOS,
    "obo": OBO,
    "sh": SH,
}

# The concept inventory: `key | parents | clinic label | registry label | synonyms | relations`.
# Parents are keys (the first is the primary one). A label of `-` leaves the concept out of that
# ontology; the registry label `=` derives it from the clinic's with the registry's style and
# seeded noise, and `!text` fixes it (no noise: these concepts carry the story). Synonyms are
# shared unless marked `a:` (clinic only) or `b:` (registry only); relations name the anatomical
# location (`loc`) and the causative agent (`agent`) of a disease.
INVENTORY = """
anatomical_entity | - | Anatomical entity | - | |
anatomical_structure | anatomical_entity | Anatomical structure | !Anatomical structure | a:Body structure |
body_region | anatomical_entity | Body region | = | Body part; Region of body |
head | body_region | Head | = | |
neck | body_region | Neck | = | Cervical region |
thorax | body_region | Thorax | = | Chest |
abdomen | body_region | Abdomen | = | Abdominal region |
pelvis | body_region | Pelvis | = | Pelvic region |
upper_limb | body_region | Upper limb | = | Arm |
lower_limb | body_region | Lower limb | = | Leg |
organ_system | anatomical_structure | Organ system | Body system | |
cardiovascular_system | organ_system | Cardiovascular system | = | Circulatory system |
respiratory_system | organ_system | Respiratory system | = | Respiratory tract |
digestive_system | organ_system | Digestive system | = | Gastrointestinal system; Alimentary system |
nervous_system | organ_system | Nervous system | = | Neural system |
urinary_system | organ_system | Urinary system | = | Renal system; Urinary tract |
immune_system | organ_system | Immune system | = | |
integumentary_system | organ_system | Integumentary system | = | Skin and appendages |
musculoskeletal_system | organ_system | Musculoskeletal system | = | |
endocrine_system | organ_system | Endocrine system | = | |
reproductive_system | organ_system | Reproductive system | - | Genital system |
organ | anatomical_structure | Organ | = | |
heart | organ | Heart | = | Cor |
lung | organ | Lung | = | Pulmo |
liver | organ | Liver | = | Hepar |
kidney | organ | Kidney | = | Ren |
brain | organ | Brain | = | Encephalon |
spinal_cord | organ | Spinal cord | = | Medulla spinalis |
stomach | organ | Stomach | = | Gaster |
esophagus | organ | Esophagus | = | Gullet |
pancreas | organ | Pancreas | = | |
spleen | organ | Spleen | = | Lien |
gallbladder | organ | Gallbladder | = | Gall bladder |
small_intestine | organ | Small intestine | = | Small bowel |
large_intestine | organ | Large intestine | = | Large bowel |
colon | large_intestine | Colon | = | |
rectum | large_intestine | Rectum | = | |
appendix | organ | Appendix | !Vermiform appendix | a:Vermiform appendix; b:Appendix vermiformis |
skin | organ | Skin | = | Cutis |
thyroid_gland | organ | Thyroid gland | = | Thyroid |
urinary_bladder | organ | Urinary bladder | = | Bladder |
prostate | organ | Prostate gland | = | Prostate |
uterus | organ | Uterus | = | Womb |
ovary | organ | Ovary | = | |
testis | organ | Testis | = | Testicle |
eye | organ | Eye | = | Eyeball |
breast | organ | Breast | = | Mammary gland |
lymph_node | organ | Lymph node | = | Lymph gland |
bone_marrow | organ | Bone marrow | = | Medulla ossium |
trachea | organ | Trachea | = | Windpipe |
organ_part | anatomical_structure | Organ part | Organ component | |
heart_valve | organ_part | Heart valve | = | Cardiac valve |
mitral_valve | heart_valve | Mitral valve | = | Bicuspid valve |
aortic_valve | heart_valve | Aortic valve | = | |
tricuspid_valve | heart_valve | Tricuspid valve | = | |
pulmonary_valve | heart_valve | Pulmonary valve | = | Pulmonic valve |
myocardium | organ_part | Myocardium | = | Heart muscle |
pericardium | organ_part | Pericardium | = | |
endocardium | organ_part | Endocardium | = | |
bronchus | organ_part | Bronchus | = | |
bronchiole | organ_part | Bronchiole | = | |
alveolus | organ_part | Pulmonary alveolus | = | Air sac |
pleura | organ_part | Pleura | = | |
cerebrum | organ_part | Cerebrum | = | |
cerebellum | organ_part | Cerebellum | = | |
brainstem | organ_part | Brainstem | = | Brain stem |
frontal_lobe | organ_part | Frontal lobe | = | |
temporal_lobe | organ_part | Temporal lobe | = | |
hippocampus | organ_part | Hippocampus | = | |
meninges | organ_part | Meninges | = | |
nephron | organ_part | Nephron | = | |
glomerulus | organ_part | Renal glomerulus | = | Glomerulus |
renal_pelvis | organ_part | Renal pelvis | = | |
gastric_mucosa | organ_part | Gastric mucosa | = | Stomach lining |
duodenum | organ_part | Duodenum | = | |
ileum | organ_part | Ileum | = | |
bile_duct | organ_part | Bile duct | = | |
pancreatic_islet | organ_part | Pancreatic islet | = | Islet of Langerhans |
epidermis | organ_part | Epidermis | = | |
dermis | organ_part | Dermis | = | |
retina | organ_part | Retina | = | |
lens | organ_part | Lens of eye | = | Crystalline lens |
cornea | organ_part | Cornea | = | |
blood_vessel | anatomical_structure | Blood vessel | = | |
artery | blood_vessel | Artery | = | |
aorta | artery | Aorta | = | |
coronary_artery | artery | Coronary artery | = | |
carotid_artery | artery | Carotid artery | = | |
pulmonary_artery | artery | Pulmonary artery | = | |
vein | blood_vessel | Vein | = | |
vena_cava | vein | Vena cava | = | |
portal_vein | vein | Portal vein | = | Hepatic portal vein |
pulmonary_vein | vein | Pulmonary vein | = | |
deep_vein | vein | Deep vein | = | |
capillary | blood_vessel | Capillary | = | |
bone | anatomical_structure | Bone | = | Bone organ |
femur | bone | Femur | = | Thigh bone |
tibia | bone | Tibia | = | Shin bone |
humerus | bone | Humerus | = | |
radius | bone | Radius | = | |
skull | bone | Skull | = | Cranium |
vertebra | bone | Vertebra | = | |
rib | bone | Rib | = | |
joint | anatomical_structure | Joint | = | Articulation |
knee_joint | joint | Knee joint | = | Knee |
hip_joint | joint | Hip joint | = | Hip |
shoulder_joint | joint | Shoulder joint | = | Shoulder |
muscle | anatomical_structure | Muscle | = | Muscle organ |
skeletal_muscle | muscle | Skeletal muscle | = | Striated muscle |
smooth_muscle | muscle | Smooth muscle | = | |
tissue | anatomical_structure | Tissue | = | |
epithelium | tissue | Epithelium | = | Epithelial tissue |
connective_tissue | tissue | Connective tissue | = | |
nervous_tissue | tissue | Nervous tissue | - | |
adipose_tissue | connective_tissue | Adipose tissue | = | Fat tissue |
blood | connective_tissue | Blood | = | |
disease | - | Disease | !Disorder | a:Disorder; b:Disease |
infectious_disease | disease | Infectious disease | !Infectious disease | Communicable disease |
viral_infection | infectious_disease | Viral infection | !Viral infection | a:Viral disease; b:Virus disease |
bacterial_infection | infectious_disease | Bacterial infection | !Bacterial infection | a:Bacterial disease |
fungal_infection | infectious_disease | Fungal infection | = | Mycosis |
parasitic_disease | infectious_disease | Parasitic disease | = | Parasitosis; Parasitic infection |
influenza | viral_infection | Influenza | = | Flu; Grippe | loc=respiratory_system agent=influenza_virus
covid19 | viral_infection | COVID-19 | = | Coronavirus disease 2019; SARS-CoV-2 infection | loc=lung agent=sars_cov_2
measles | viral_infection | Measles | = | Rubeola | loc=skin agent=measles_virus
mumps | viral_infection | Mumps | = | Epidemic parotitis |
chickenpox | viral_infection | Varicella | = | Chickenpox | loc=skin agent=vzv
shingles | viral_infection | Herpes zoster | = | Shingles | loc=skin agent=vzv
hiv_infection | viral_infection | HIV infection | = | Human immunodeficiency virus infection | agent=hiv
viral_hepatitis | viral_infection | Viral hepatitis | = | | loc=liver
hepatitis_a | viral_hepatitis | Hepatitis A | = | | loc=liver agent=hav
hepatitis_b | viral_hepatitis | Hepatitis B | = | | loc=liver agent=hbv
hepatitis_c | viral_hepatitis | Hepatitis C | = | | loc=liver agent=hcv
dengue | viral_infection | Dengue fever | = | Dengue; Breakbone fever | agent=dengue_virus
common_cold | viral_infection | Common cold | = | Acute nasopharyngitis | loc=respiratory_system
rabies | viral_infection | Rabies | - | Hydrophobia | loc=nervous_system
viral_pneumonia | viral_infection, pneumonia | Viral pneumonia | = | | loc=lung
tuberculosis | bacterial_infection | Tuberculosis | !TB | a:TB; b:Tuberculosis | loc=lung agent=m_tuberculosis
cholera | bacterial_infection | Cholera | = | | loc=small_intestine agent=v_cholerae
tetanus | bacterial_infection | Tetanus | = | Lockjaw | agent=c_tetani
lyme_disease | bacterial_infection | Lyme disease | = | Lyme borreliosis | agent=b_burgdorferi
syphilis | bacterial_infection | Syphilis | = | Lues | agent=t_pallidum
pertussis | bacterial_infection | Pertussis | = | Whooping cough | loc=trachea agent=b_pertussis
typhoid | bacterial_infection | Typhoid fever | = | Enteric fever | loc=small_intestine agent=s_typhi
strep_throat | bacterial_infection | Streptococcal pharyngitis | = | Strep throat | agent=s_pyogenes
bacterial_pneumonia | bacterial_infection, pneumonia | Bacterial pneumonia | = | | loc=lung agent=s_pneumoniae
bacterial_meningitis | bacterial_infection, meningitis | Bacterial meningitis | = | | loc=meninges
urinary_tract_infection | bacterial_infection | Urinary tract infection | = | UTI | loc=urinary_system agent=e_coli
candidiasis | fungal_infection | Candidiasis | = | Thrush; Moniliasis | agent=candida
aspergillosis | fungal_infection | Aspergillosis | = | | loc=lung agent=aspergillus
cryptococcosis | fungal_infection | Cryptococcosis | - | |
histoplasmosis | fungal_infection | - | Histoplasmosis | | loc=lung
malaria | parasitic_disease | Malaria | = | Paludism | loc=blood agent=p_falciparum
toxoplasmosis | parasitic_disease | Toxoplasmosis | = | | agent=t_gondii
schistosomiasis | parasitic_disease | Schistosomiasis | = | Bilharzia | agent=schistosoma
giardiasis | parasitic_disease | - | Giardiasis | | loc=small_intestine
neoplasm | disease | Neoplasm | = | Tumor; Neoplastic disease |
benign_neoplasm | neoplasm | Benign neoplasm | = | Benign tumor |
malignant_neoplasm | neoplasm | Malignant neoplasm | = | Cancer; Malignancy |
lipoma | benign_neoplasm | Lipoma | = | | loc=adipose_tissue
leiomyoma | benign_neoplasm | Uterine leiomyoma | = | Uterine fibroid | loc=uterus
adenoma | benign_neoplasm | Adenoma | = | |
carcinoma | malignant_neoplasm | Carcinoma | = | |
lung_carcinoma | carcinoma | Lung carcinoma | = | Lung cancer | loc=lung
breast_carcinoma | carcinoma | Breast carcinoma | = | Breast cancer | loc=breast
colorectal_carcinoma | carcinoma | Colorectal carcinoma | = | Colorectal cancer; Bowel cancer | loc=colon
hepatocellular_carcinoma | carcinoma | Hepatocellular carcinoma | = | Liver cancer; Hepatoma | loc=liver
pancreatic_carcinoma | carcinoma | Pancreatic carcinoma | = | Pancreatic cancer | loc=pancreas
prostate_carcinoma | carcinoma | Prostate carcinoma | = | Prostate cancer | loc=prostate
renal_cell_carcinoma | carcinoma | Renal cell carcinoma | = | Kidney cancer | loc=kidney
thyroid_carcinoma | carcinoma | Thyroid carcinoma | = | Thyroid cancer | loc=thyroid_gland
gastric_carcinoma | carcinoma | Gastric carcinoma | = | Stomach cancer | loc=stomach
melanoma | malignant_neoplasm | Melanoma | = | Malignant melanoma | loc=skin
lymphoma | malignant_neoplasm | Lymphoma | = | | loc=lymph_node
hodgkin_lymphoma | lymphoma | Hodgkin lymphoma | = | Hodgkin disease | loc=lymph_node
non_hodgkin_lymphoma | lymphoma | Non-Hodgkin lymphoma | = | | loc=lymph_node
leukemia | malignant_neoplasm | Leukemia | = | | loc=bone_marrow
acute_myeloid_leukemia | leukemia | Acute myeloid leukemia | = | AML | loc=bone_marrow
chronic_lymphocytic_leukemia | leukemia | Chronic lymphocytic leukemia | = | CLL | loc=bone_marrow
glioblastoma | malignant_neoplasm | Glioblastoma | = | Glioblastoma multiforme | loc=brain
osteosarcoma | malignant_neoplasm | Osteosarcoma | - | | loc=bone
cardiovascular_disease | disease | Cardiovascular disease | = | Circulatory system disease |
hypertension | cardiovascular_disease | Hypertension | = | High blood pressure | loc=artery
coronary_disease | cardiovascular_disease | Coronary artery disease | = | Ischemic heart disease | loc=coronary_artery
myocardial_infarction | coronary_disease | Myocardial infarction | = | Heart attack | loc=myocardium
heart_failure | cardiovascular_disease | Heart failure | = | Cardiac failure | loc=heart
arrhythmia | cardiovascular_disease | Cardiac arrhythmia | = | Arrhythmia; Dysrhythmia | loc=heart
atrial_fibrillation | arrhythmia | Atrial fibrillation | = | | loc=heart
cardiomyopathy | cardiovascular_disease | Cardiomyopathy | = | | loc=myocardium
valve_disease | cardiovascular_disease | Heart valve disease | = | Valvular heart disease | loc=heart_valve
aortic_stenosis | valve_disease | Aortic valve stenosis | = | Aortic stenosis | loc=aortic_valve
mitral_regurgitation | valve_disease | Mitral valve regurgitation | = | Mitral insufficiency | loc=mitral_valve
endocarditis | cardiovascular_disease | Endocarditis | = | | loc=endocardium
pericarditis | cardiovascular_disease | Pericarditis | = | | loc=pericardium
myocarditis | cardiovascular_disease | Myocarditis | = | | loc=myocardium
atherosclerosis | cardiovascular_disease | Atherosclerosis | = | | loc=artery
aortic_aneurysm | cardiovascular_disease | Aortic aneurysm | = | | loc=aorta
deep_vein_thrombosis | cardiovascular_disease | Deep vein thrombosis | = | DVT | loc=deep_vein
shock | cardiovascular_disease | Shock | - | a:Circulatory shock |
respiratory_disease | disease | Respiratory disease | = | Respiratory tract disease |
asthma | respiratory_disease | Asthma | = | Bronchial asthma | loc=bronchus
copd | respiratory_disease | Chronic obstructive pulmonary disease | = | COPD | loc=lung
emphysema | copd | Emphysema | = | Pulmonary emphysema | loc=alveolus
bronchitis | respiratory_disease | Bronchitis | = | | loc=bronchus
acute_bronchitis | bronchitis | Acute bronchitis | = | | loc=bronchus
chronic_bronchitis | bronchitis, copd | Chronic bronchitis | = | | loc=bronchus
pneumonia | respiratory_disease | Pneumonia | !Pneumonia | | loc=lung
chemical_pneumonitis | pneumonia | Chemical pneumonitis | !Chemical pneumonitis | Aspiration pneumonitis | loc=lung
pulmonary_fibrosis | respiratory_disease | Pulmonary fibrosis | = | Lung fibrosis | loc=lung
pulmonary_embolism | respiratory_disease | Pulmonary embolism | = | | loc=pulmonary_artery
pleurisy | respiratory_disease | Pleurisy | = | Pleuritis | loc=pleura
cystic_fibrosis | respiratory_disease | Cystic fibrosis | = | Mucoviscidosis | loc=lung
digestive_disease | disease | Digestive system disease | !Digestive system disease | Gastrointestinal disease |
gastritis | digestive_disease | Gastritis | = | | loc=gastric_mucosa
peptic_ulcer | digestive_disease | Peptic ulcer disease | = | Peptic ulcer | loc=stomach
gastric_ulcer | peptic_ulcer | Gastric ulcer | = | Stomach ulcer | loc=stomach
duodenal_ulcer | peptic_ulcer | Duodenal ulcer | = | | loc=duodenum
gerd | digestive_disease | Gastroesophageal reflux disease | = | GERD; Acid reflux | loc=esophagus
liver_disease | digestive_disease | Liver disease | = | Hepatic disease; Hepatopathy | loc=liver
cirrhosis | liver_disease | Cirrhosis of liver | = | Liver cirrhosis; Hepatic cirrhosis | loc=liver
fatty_liver | liver_disease | Fatty liver disease | = | Hepatic steatosis | loc=liver
alcoholic_hepatitis | liver_disease | Alcoholic hepatitis | = | | loc=liver
pancreatitis | digestive_disease | Pancreatitis | = | | loc=pancreas
acute_pancreatitis | pancreatitis | Acute pancreatitis | = | | loc=pancreas
chronic_pancreatitis | pancreatitis | Chronic pancreatitis | = | | loc=pancreas
appendicitis | digestive_disease | Appendicitis | !Appendicitis | | loc=appendix
inflammatory_bowel_disease | digestive_disease | Inflammatory bowel disease | = | IBD | loc=large_intestine
crohn_disease | inflammatory_bowel_disease | Crohn disease | = | Regional enteritis | loc=ileum
ulcerative_colitis | inflammatory_bowel_disease | Ulcerative colitis | = | | loc=colon
cholecystitis | digestive_disease | Cholecystitis | = | | loc=gallbladder
cholelithiasis | digestive_disease | Cholelithiasis | = | Gallstones | loc=gallbladder
celiac_disease | digestive_disease | Celiac disease | = | Gluten enteropathy | loc=small_intestine
irritable_bowel_syndrome | digestive_disease | Irritable bowel syndrome | = | IBS | loc=large_intestine
diverticulitis | digestive_disease | - | Diverticulitis | | loc=colon
nervous_system_disease | disease | Nervous system disease | = | Neurological disorder |
neurodegenerative_disease | nervous_system_disease | Neurodegenerative disease | - | |
epilepsy | nervous_system_disease | Epilepsy | = | Seizure disorder | loc=brain
migraine | nervous_system_disease | Migraine | = | | loc=brain
parkinson_disease | neurodegenerative_disease | Parkinson disease | = | Paralysis agitans | loc=brainstem
alzheimer_disease | neurodegenerative_disease | Alzheimer disease | = | | loc=hippocampus
amyotrophic_lateral_sclerosis | neurodegenerative_disease | Amyotrophic lateral sclerosis | - | ALS | loc=spinal_cord
multiple_sclerosis | nervous_system_disease | Multiple sclerosis | = | | loc=brain
stroke | nervous_system_disease | Stroke | = | Cerebrovascular accident | loc=brain
ischemic_stroke | stroke | Ischemic stroke | = | Cerebral infarction | loc=brain
hemorrhagic_stroke | stroke | Hemorrhagic stroke | = | Intracerebral hemorrhage | loc=brain
meningitis | nervous_system_disease | Meningitis | = | | loc=meninges
metabolic_disease | disease | Metabolic disease | = | Metabolic disorder |
endocrine_disease | disease | Endocrine system disease | - | Endocrinopathy |
diabetes | metabolic_disease | Diabetes mellitus | = | Diabetes |
type1_diabetes | diabetes | Type 1 diabetes mellitus | = | Insulin-dependent diabetes | loc=pancreatic_islet
type2_diabetes | diabetes | Type 2 diabetes mellitus | = | Non-insulin-dependent diabetes; Adult-onset diabetes |
gestational_diabetes | diabetes | Gestational diabetes | = | |
hypothyroidism | endocrine_disease | Hypothyroidism | = | Underactive thyroid | loc=thyroid_gland
hyperthyroidism | endocrine_disease | Hyperthyroidism | = | Overactive thyroid; Thyrotoxicosis | loc=thyroid_gland
graves_disease | hyperthyroidism | Graves disease | = | | loc=thyroid_gland
gout | metabolic_disease | Gout | = | | loc=joint
hyperlipidemia | metabolic_disease | Hyperlipidemia | = | |
obesity | metabolic_disease | Obesity | = | |
kidney_disease | disease | Kidney disease | = | Renal disease; Nephropathy | loc=kidney
chronic_kidney_disease | kidney_disease | Chronic kidney disease | = | CKD; Chronic renal failure | loc=kidney
acute_kidney_injury | kidney_disease | Acute kidney injury | = | Acute renal failure | loc=kidney
nephrolithiasis | kidney_disease | Nephrolithiasis | = | Kidney stone; Renal calculus | loc=kidney
glomerulonephritis | kidney_disease | Glomerulonephritis | = | | loc=glomerulus
polycystic_kidney_disease | kidney_disease | Polycystic kidney disease | = | | loc=kidney
skin_disease | disease | Skin disease | = | Dermatosis | loc=skin
psoriasis | skin_disease | Psoriasis | = | | loc=skin
atopic_dermatitis | skin_disease | Atopic dermatitis | = | Eczema; Atopic eczema | loc=skin
acne | skin_disease | Acne vulgaris | = | Acne | loc=skin
urticaria | skin_disease | Urticaria | = | Hives | loc=skin
vitiligo | skin_disease | Vitiligo | - | | loc=skin
rosacea | skin_disease | - | Rosacea | | loc=skin
musculoskeletal_disease | disease | Musculoskeletal disease | = | |
osteoarthritis | musculoskeletal_disease | Osteoarthritis | = | Degenerative joint disease | loc=joint
rheumatoid_arthritis | musculoskeletal_disease | Rheumatoid arthritis | = | | loc=joint
osteoporosis | musculoskeletal_disease | Osteoporosis | = | | loc=bone
lupus | musculoskeletal_disease | Systemic lupus erythematosus | = | SLE; Lupus |
blood_disease | disease | Hematologic disease | = | Blood disorder | loc=blood
anemia | blood_disease | Anemia | = | | loc=blood
iron_deficiency_anemia | anemia | Iron deficiency anemia | = | | loc=blood
sickle_cell_anemia | anemia | Sickle cell anemia | = | Sickle cell disease | loc=blood
hemophilia | blood_disease | Hemophilia | = | | loc=blood
thrombocytopenia | blood_disease | Thrombocytopenia | = | Low platelet count | loc=blood
mental_disorder | disease | Mental disorder | = | Psychiatric disorder |
depression | mental_disorder | Major depressive disorder | = | Clinical depression |
schizophrenia | mental_disorder | Schizophrenia | = | |
bipolar_disorder | mental_disorder | Bipolar disorder | = | Manic depression |
anxiety_disorder | mental_disorder | Generalized anxiety disorder | = | |
injury | - | Injury | !Injury | Trauma |
fracture | injury | Fracture | = | Bone fracture | loc=bone
femur_fracture | fracture | Femur fracture | = | Fracture of femur | loc=femur
hip_fracture | fracture | Hip fracture | = | | loc=hip_joint
burn | injury | Burn | = | Thermal injury | loc=skin
concussion | injury | Concussion | = | Mild traumatic brain injury | loc=brain
sprain | injury | Sprain | = | | loc=joint
dislocation | injury | Joint dislocation | = | Luxation | loc=joint
poisoning | injury | Poisoning | = | Intoxication |
frostbite | injury | Frostbite | - | | loc=skin
electric_shock | injury | - | !Electric shock | b:Shock; b:Electrical injury |
organism | - | Organism | = | |
pathogen | organism | Pathogen | = | Infectious agent |
virus | pathogen | Virus | = | |
bacterium | pathogen | Bacterium | = | Bacteria |
fungus | pathogen | Fungus | = | Fungi |
parasite | pathogen | Parasite | = | Parasitic organism |
influenza_virus | virus | Influenza virus | = | |
sars_cov_2 | virus | SARS-CoV-2 | = | Severe acute respiratory syndrome coronavirus 2 |
measles_virus | virus | Measles virus | = | Measles morbillivirus |
vzv | virus | Varicella zoster virus | = | Human herpesvirus 3 |
hiv | virus | Human immunodeficiency virus | = | HIV |
hav | virus | Hepatitis A virus | = | |
hbv | virus | Hepatitis B virus | = | |
hcv | virus | Hepatitis C virus | = | |
dengue_virus | virus | Dengue virus | = | |
m_tuberculosis | bacterium | Mycobacterium tuberculosis | = | Tubercle bacillus |
v_cholerae | bacterium | Vibrio cholerae | = | |
c_tetani | bacterium | Clostridium tetani | = | |
b_burgdorferi | bacterium | Borrelia burgdorferi | = | |
t_pallidum | bacterium | Treponema pallidum | = | |
b_pertussis | bacterium | Bordetella pertussis | = | |
s_typhi | bacterium | Salmonella Typhi | = | |
s_pneumoniae | bacterium | Streptococcus pneumoniae | = | Pneumococcus |
s_pyogenes | bacterium | Streptococcus pyogenes | = | Group A streptococcus |
e_coli | bacterium | Escherichia coli | = | |
candida | fungus | Candida albicans | = | |
aspergillus | fungus | Aspergillus fumigatus | = | |
p_falciparum | parasite | Plasmodium falciparum | = | |
t_gondii | parasite | Toxoplasma gondii | = | |
schistosoma | parasite | Schistosoma mansoni | = | |
"""

# Where the registry classifies a concept differently from the clinic (a modelling difference,
# not an error: no axiom forbids it).
REGISTRY_PARENTS = {
    "stroke": ("cardiovascular_disease",),
    "hypothyroidism": ("metabolic_disease",),
    "hyperthyroidism": ("metabolic_disease",),
}

# The deliberate modelling errors of the registry: concept -> (wrong parents, the summary).
ERRATA = {
    "tuberculosis": (
        ("viral_infection",),
        "The registry files tuberculosis, a bacterial disease, under viral infections. The clinic "
        "keeps viral and bacterial infections disjoint, so the correspondence Tuberculosis = TB "
        "makes both classes unsatisfiable.",
    ),
    "appendix": (
        ("digestive_disease",),
        "The registry files the vermiform appendix, an organ, under digestive system diseases. "
        "The clinic keeps anatomical entities and diseases disjoint, so Appendix = Vermiform "
        "appendix makes both classes unsatisfiable, with them Appendicitis, which needs an appendix, "
        "and a case coded with the appendix passes as a disease.",
    ),
}
HOMONYM = (
    "shock",
    "electric_shock",
    "The clinic's Shock (circulatory failure) and the registry's Electric shock (an injury, "
    "synonym Shock) share a name: the lexical matcher pairs them, and the clinic's disjointness "
    "of diseases and injuries makes the false correspondence incoherent.",
)

# British spellings of the registry (whole words, case preserved on the first letter).
BRITISH = {
    "anemia": "anaemia",
    "esophagus": "oesophagus",
    "gastroesophageal": "gastro-oesophageal",
    "hemorrhage": "haemorrhage",
    "hemorrhagic": "haemorrhagic",
    "hematologic": "haematological",
    "hemophilia": "haemophilia",
    "hyperlipidemia": "hyperlipidaemia",
    "ischemic": "ischaemic",
    "leukemia": "leukaemia",
    "tumor": "tumour",
    "celiac": "coeliac",
    "generalized": "generalised",
    "edema": "oedema",
    "gerd": "gord",
}
MODIFIERS = {
    "acute",
    "chronic",
    "viral",
    "bacterial",
    "benign",
    "malignant",
    "atopic",
    "alcoholic",
    "iron",
    "deep",
    "fatty",
    "pulmonary",
    "renal",
    "gastric",
    "duodenal",
    "ulcerative",
}

CASE_ERRORS = (
    ("missing_onset", "the onset date is missing"),
    ("bad_case_id", "the case ID does not follow the pattern C-0000"),
    ("invalid_date", "the onset is not a valid xsd:date"),
    ("birth_year", "the patient's birth year is before 1900"),
    ("bad_sex", "the patient's sex is not one of the coded values"),
    ("two_diagnoses", "the case has two diagnoses"),
    ("anatomy_as_diagnosis", "the diagnosis is an anatomical structure"),
    ("unknown_code", "the diagnosis code exists in neither ontology"),
    ("missing_patient", "the case has no patient"),
    ("disease_as_site", "the site is a disease"),
)


class SplitMix64:
    """Steele, Lea and Flood's SplitMix64: the same sequence for a seed on every platform."""

    MASK = (1 << 64) - 1

    def __init__(self, seed: int) -> None:
        self.state = seed & self.MASK

    def next(self) -> int:
        self.state = (self.state + 0x9E3779B97F4A7C15) & self.MASK
        z = self.state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & self.MASK
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & self.MASK
        return z ^ (z >> 31)

    def random(self) -> float:
        return (self.next() >> 11) / float(1 << 53)

    def below(self, n: int) -> int:
        """A uniform integer in [0, n) (rejection sampling, no modulo bias)."""
        limit = (1 << 64) - (1 << 64) % n
        while True:
            x = self.next()
            if x < limit:
                return x % n

    def chance(self, p: float) -> bool:
        return self.random() < p

    def choice(self, items: list[Any] | tuple[Any, ...]) -> Any:
        return items[self.below(len(items))]

    def shuffle(self, items: list[Any]) -> None:
        for i in range(len(items) - 1, 0, -1):
            j = self.below(i + 1)
            items[i], items[j] = items[j], items[i]

    def fork(self, label: str) -> SplitMix64:
        """An independent stream for one part of the data, so that parts do not shift each other."""
        digest = hashlib.sha256(f"{self.state}:{label}".encode()).digest()
        return SplitMix64(int.from_bytes(digest[:8], "big"))


@dataclass
class Concept:
    key: str
    parents: tuple[str, ...]
    a: str | None
    b: str | None
    fixed: bool
    shared: tuple[str, ...]
    only_a: tuple[str, ...]
    only_b: tuple[str, ...]
    loc: str | None = None
    agent: str | None = None


def inventory() -> dict[str, Concept]:
    out: dict[str, Concept] = {}
    for line in INVENTORY.strip().splitlines():
        key, parents, a, b, synonyms, relations = (part.strip() for part in line.split("|"))
        shared, only_a, only_b = [], [], []
        for s in (x.strip() for x in synonyms.split(";")):
            if not s:
                continue
            if s.startswith("a:"):
                only_a.append(s[2:])
            elif s.startswith("b:"):
                only_b.append(s[2:])
            else:
                shared.append(s)
        rel = dict(item.split("=") for item in relations.split())
        c = Concept(
            key=key,
            parents=() if parents == "-" else tuple(p.strip() for p in parents.split(",")),
            a=None if a == "-" else a,
            b=None if b == "-" else b.lstrip("!"),
            fixed=b.startswith("!"),
            shared=tuple(shared),
            only_a=tuple(only_a),
            only_b=tuple(only_b),
            loc=rel.get("loc"),
            agent=rel.get("agent"),
        )
        if key in out:
            raise ValueError(f"duplicate concept {key}")
        out[key] = c
    for c in out.values():
        for p in (*c.parents, c.loc, c.agent):
            if p is not None and p not in out:
                raise ValueError(f"{c.key}: unknown concept {p}")
    return out


def camel(label: str) -> str:
    words = re.findall(r"[A-Za-z0-9]+", label)
    return "".join(w if w.isupper() else w[:1].upper() + w[1:] for w in words)


def british(label: str) -> str:
    def swap(m: re.Match[str]) -> str:
        word = m.group(0)
        repl = BRITISH.get(word.lower())
        if repl is None:
            return word
        if word.isupper():
            return repl.upper()
        return repl[:1].upper() + repl[1:] if word[:1].isupper() else repl

    return re.sub(r"[A-Za-z]+", swap, label)


def typo(label: str, rng: SplitMix64) -> str:
    """Swaps two adjacent interior letters of the longest word (a keyboard slip)."""
    words = label.split(" ")
    i = max(range(len(words)), key=lambda k: (len(words[k]), -k))
    w = words[i]
    if len(w) < 7:
        return label
    j = 2 + rng.below(len(w) - 4)
    words[i] = w[:j] + w[j + 1] + w[j] + w[j + 2 :]
    return " ".join(words)


@dataclass
class Side:
    """One ontology: its entities' IRIs, labels and asserted parents."""

    name: str
    iri: dict[str, str] = field(default_factory=dict)
    label: dict[str, str | None] = field(default_factory=dict)
    label_property: dict[str, str] = field(default_factory=dict)
    synonyms: dict[str, list[tuple[str, str]]] = field(default_factory=dict)
    parents: dict[str, tuple[str, ...]] = field(default_factory=dict)


def present_parents(key: str, parents: tuple[str, ...], present: set[str], c: dict[str, Concept]) -> tuple[str, ...]:
    """The nearest ancestors along `parents` that are present."""
    out: list[str] = []
    for p in parents:
        if p in present:
            if p not in out:
                out.append(p)
        else:
            for q in present_parents(p, c[p].parents, present, c):
                if q not in out:
                    out.append(q)
    return tuple(out)


def build_clinic(c: dict[str, Concept], rng: SplitMix64) -> Side:
    side = Side("clinic")
    present = {k for k, x in c.items() if x.a is not None}
    used: set[str] = set()
    for key in sorted(present):
        x = c[key]
        assert x.a is not None
        local = camel(x.a)
        if local in used:
            raise ValueError(f"two clinic classes named {local}")
        used.add(local)
        side.iri[key] = CLINIC + local
        side.label[key] = x.a
        side.label_property[key] = RDFS + "label"
        syn = [(SKOS + "altLabel", s) for s in x.only_a]
        for s in x.shared:
            if x.fixed or rng.chance(0.5):
                syn.append((SKOS + "altLabel", s))
        side.synonyms[key] = syn
        side.parents[key] = present_parents(key, x.parents, present, c)
    return side


def build_registry(c: dict[str, Concept], rng: SplitMix64) -> Side:
    side = Side("registry")
    present = sorted(k for k, x in c.items() if x.b is not None)
    codes = list(range(len(present)))
    rng.fork("codes").shuffle(codes)
    labels = rng.fork("labels")
    structure = rng.fork("structure")
    present_set = set(present)
    for n, key in zip(codes, present, strict=True):
        x = c[key]
        assert x.b is not None
        side.iri[key] = f"{REGISTRY}R{10017 + 7 * n:05d}"
        syn: list[tuple[str, str]] = [(SKOS + "altLabel", s) for s in x.only_b]
        if x.fixed:
            label: str | None = x.b
            syn += [(SKOS + "altLabel", s) for s in x.shared]
            side.label_property[key] = SKOS + "prefLabel"
        else:
            base = x.a if x.b == "=" and x.a is not None else x.b
            label = british(base)
            others = [british(s) for s in x.shared]
            if others and labels.chance(0.18):
                label, others = others[0], [label, *others[1:]]
            elif len(label.split()) >= 2 and label.split()[0].lower() in MODIFIERS and labels.chance(0.3):
                first, rest = label.split(" ", 1)
                label = f"{rest[:1].upper()}{rest[1:]}, {first.lower()}"
            if labels.chance(0.06):
                label = typo(label, labels)
            for s in others:
                if labels.chance(0.7):
                    prop = OBO + "hasExactSynonym" if labels.chance(0.3) else SKOS + "altLabel"
                    syn.append((prop, s))
            if labels.chance(0.025):
                label = None
            side.label_property[key] = SKOS + "prefLabel" if labels.chance(0.4) else RDFS + "label"
        side.label[key] = label
        side.synonyms[key] = syn
        parents = REGISTRY_PARENTS.get(key, x.parents)
        if key in ERRATA:
            parents = ERRATA[key][0]
        found = present_parents(key, parents, present_set, c)
        if not x.fixed and key not in ERRATA and found and structure.chance(0.07):
            # Structure noise: the registry attaches the class to a grandparent.
            up = side_parents_of(found[0], c, present_set)
            if up:
                found = (up[0], *found[1:])
        side.parents[key] = found
    return side


def side_parents_of(key: str, c: dict[str, Concept], present: set[str]) -> tuple[str, ...]:
    return present_parents(key, REGISTRY_PARENTS.get(key, c[key].parents), present, c)


class Turtle:
    """A small deterministic Turtle writer for the shapes of data this script makes."""

    def __init__(self, prefixes: dict[str, str]) -> None:
        self.prefixes = prefixes
        self.blocks: list[str] = []

    def iri(self, value: str) -> str:
        for prefix, ns in self.prefixes.items():
            if value.startswith(ns) and re.fullmatch(r"[A-Za-z0-9_]*", value[len(ns) :]):
                return f"{prefix}:{value[len(ns) :]}"
        return f"<{value}>"

    @staticmethod
    def string(text: str, lang: str | None = None, datatype: str | None = None) -> str:
        escaped = text.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n")
        if lang:
            return f'"{escaped}"@{lang}'
        if datatype:
            return f'"{escaped}"^^{datatype}'
        return f'"{escaped}"'

    def subject(self, subject: str, pairs: list[tuple[str, str]]) -> None:
        """One block: `subject p1 o1 ; p2 o2 .` with objects already written as Turtle terms."""
        lines = [subject]
        for i, (p, o) in enumerate(pairs):
            end = " ." if i == len(pairs) - 1 else " ;"
            lines.append(f"    {p} {o}{end}")
        self.blocks.append("\n".join(lines))

    def raw(self, text: str) -> None:
        self.blocks.append(text)

    def text(self, header: str) -> str:
        used = [p for p, ns in self.prefixes.items()]
        lines = [f"# {line}" if line else "#" for line in header.splitlines()]
        lines += [f"@prefix {p}: <{self.prefixes[p]}> ." for p in used]
        return "\n".join(lines) + "\n\n" + "\n\n".join(self.blocks) + "\n"


def ontology_turtle(
    side: Side,
    c: dict[str, Concept],
    header: dict[str, str],
    props: dict[str, dict[str, Any]],
    disjoint: list[tuple[str, ...]],
    lang: str,
    rng: SplitMix64,
    comment: str,
) -> str:
    ns = CLINIC if side.name == "clinic" else REGISTRY
    prefix = "clinic" if side.name == "clinic" else "rd"
    t = Turtle({prefix: ns, "rdf": RDF, "rdfs": RDFS, "owl": OWL, "skos": SKOS, "obo": OBO})
    t.subject(
        f"<{header['iri']}>",
        [
            ("a", "owl:Ontology"),
            ("rdfs:label", t.string(header["title"], lang)),
            ("owl:versionInfo", t.string(header["version"])),
            ("rdfs:comment", t.string(comment, lang)),
        ],
    )
    for p in props.values():
        pairs = [("a", "owl:ObjectProperty"), (t.iri(p["label_property"]), t.string(p["label"], lang))]
        pairs += [(t.iri(prop), t.string(s, lang)) for prop, s in p["synonyms"]]
        # (Diseases and injuries have a location. There is no domain for it, for the two are disjoint.)
        if p["domain"] is not None:
            pairs.append(("rdfs:domain", t.iri(side.iri[p["domain"]])))
        pairs.append(("rdfs:range", t.iri(side.iri[p["range"]])))
        t.subject(t.iri(p["iri"]), pairs)
    restrictions = rng.fork("restrictions")
    for key in sorted(side.iri, key=lambda k: side.iri[k]):
        x = c[key]
        pairs = [("a", "owl:Class")]
        label = side.label[key]
        if label is not None:
            pairs.append((t.iri(side.label_property[key]), t.string(label, lang)))
        pairs += [(t.iri(prop), t.string(s, lang)) for prop, s in side.synonyms[key]]
        pairs += [("rdfs:subClassOf", t.iri(side.iri[p])) for p in side.parents[key]]
        for prop, target in (("location", x.loc), ("agent", x.agent)):
            if target is None or target not in side.iri:
                continue
            if side.name == "registry" and not x.fixed and not restrictions.chance(0.75):
                continue
            # (A member of what the registry has misplaced would be a disease and the location of one. That
            # contradicts the clinic whether or not the two classes correspond, so no repair would be small.)
            if side.name == "registry" and target in ERRATA:
                continue
            restriction = (
                f"[ a owl:Restriction ; owl:onProperty {t.iri(props[prop]['iri'])} ; "
                f"owl:someValuesFrom {t.iri(side.iri[target])} ]"
            )
            pairs.append(("rdfs:subClassOf", restriction))
        t.subject(t.iri(side.iri[key]), pairs)
    for group in disjoint:
        members = [t.iri(side.iri[k]) for k in group]
        if len(members) == 2:
            t.raw(f"{members[0]} owl:disjointWith {members[1]} .")
        else:
            t.raw(f"[] a owl:AllDisjointClasses ;\n    owl:members ( {' '.join(members)} ) .")
    return t.text(header["banner"])


def descendants(key: str, side: Side) -> set[str]:
    children: dict[str, list[str]] = {}
    for k, ps in side.parents.items():
        for p in ps:
            children.setdefault(p, []).append(k)
    out, stack = set(), [key]
    while stack:
        k = stack.pop()
        for ch in children.get(k, []):
            if ch not in out:
                out.add(ch)
                stack.append(ch)
    return out


def generate(seed: int = DEFAULT_SEED, cases: int = DEFAULT_CASES) -> dict[str, str]:
    """The bundle: file name -> text."""
    c = inventory()
    rng = SplitMix64(seed)
    clinic = build_clinic(c, rng.fork("clinic"))
    registry = build_registry(c, rng.fork("registry"))
    clinic_props = {
        "location": {
            "iri": CLINIC + "hasLocation",
            "label": "has location",
            "label_property": RDFS + "label",
            "synonyms": [],
            "domain": None,
            "range": "anatomical_entity",
        },
        "agent": {
            "iri": CLINIC + "causedBy",
            "label": "caused by",
            "label_property": RDFS + "label",
            "synonyms": [],
            "domain": "infectious_disease",
            "range": "pathogen",
        },
    }
    registry_props = {
        "location": {
            "iri": REGISTRY + "P001",
            "label": "finding site",
            "label_property": SKOS + "prefLabel",
            "synonyms": [(SKOS + "altLabel", "has location")],
            "domain": None,
            "range": "anatomical_structure",
        },
        "agent": {
            "iri": REGISTRY + "P002",
            "label": "causative agent",
            "label_property": SKOS + "prefLabel",
            "synonyms": [(SKOS + "altLabel", "caused by")],
            "domain": "infectious_disease",
            "range": "organism",
        },
    }
    comment = (
        f"Synthetic data for the Chronograph Ontology Studio, generated by scripts/ontology_studio_data.py "
        f"(seed {seed}). Not a medical classification."
    )
    files: dict[str, str] = {}
    files["clinic.ttl"] = ontology_turtle(
        clinic,
        c,
        {
            "iri": "http://clinic.example/onto",
            "title": "Clinic disease and anatomy classification",
            "version": "2026.1",
            "banner": "Clinic disease and anatomy classification (synthetic).\n"
            f"Generated by scripts/ontology_studio_data.py, seed {seed}. Do not edit by hand.",
        },
        clinic_props,
        [
            ("anatomical_entity", "disease", "injury", "organism"),
            ("viral_infection", "bacterial_infection", "fungal_infection", "parasitic_disease"),
            ("benign_neoplasm", "malignant_neoplasm"),
            ("virus", "bacterium", "fungus", "parasite"),
        ],
        "en",
        rng.fork("clinic-turtle"),
        comment,
    )
    files["registry.ttl"] = ontology_turtle(
        registry,
        c,
        {
            "iri": "http://registry.example/rd",
            "title": "Research registry of disorders",
            "version": "R7",
            "banner": "Research registry of disorders (synthetic).\n"
            f"Generated by scripts/ontology_studio_data.py, seed {seed}. Do not edit by hand.",
        },
        registry_props,
        [("viral_infection", "bacterial_infection")],
        "en-GB",
        rng.fork("registry-turtle"),
        comment,
    )
    reference = [
        {"source": clinic.iri[k], "target": registry.iri[k], "relation": "=", "kind": "class"}
        for k in sorted(set(clinic.iri) & set(registry.iri), key=lambda k: clinic.iri[k])
    ]
    reference += [
        {"source": clinic_props[p]["iri"], "target": registry_props[p]["iri"], "relation": "=", "kind": "property"}
        for p in sorted(clinic_props)
    ]
    case_text, data_errors = case_reports(c, clinic, registry, rng.fork("cases"), cases)
    files["cases.ttl"] = case_text
    files["shapes.ttl"] = SHAPES.format(seed=seed)
    scenario = curator_scenario(c, clinic, registry)

    def dependents(key: str) -> list[str]:
        """The classes whose members need one of ``key``, as location or agent: they can have none if it has none."""
        needing = [k for k, x in sorted(c.items()) if key in (x.loc, x.agent)]
        return [side.iri[k] for k in needing for side in (clinic, registry) if k in side.iri]

    manifest = {
        "generator": "scripts/ontology_studio_data.py",
        "generator_version": GENERATOR_VERSION,
        "seed": seed,
        "license": "MIT OR Apache-2.0 (generated by Chronograph's own script; no third-party data)",
        "files": {
            "clinic": "clinic.ttl",
            "registry": "registry.ttl",
            "cases": "cases.ttl",
            "shapes": "shapes.ttl",
        },
        "sha256": {name: hashlib.sha256(text.encode()).hexdigest() for name, text in sorted(files.items())},
        "ontologies": {
            "clinic": {
                "title": "Clinic disease and anatomy classification",
                "short": "Clinic",
                "iri": "http://clinic.example/onto",
                "namespace": CLINIC,
                "prefix": "clinic",
            },
            "registry": {
                "title": "Research registry of disorders",
                "short": "Registry",
                "iri": "http://registry.example/rd",
                "namespace": REGISTRY,
                "prefix": "rd",
            },
        },
        "prefixes": PREFIXES,
        "roots": {
            "disease": clinic.iri["disease"],
            "injury": clinic.iri["injury"],
            "anatomy": clinic.iri["anatomical_entity"],
        },
        "reference": reference,
        "errata": [
            {
                "id": key.replace("_", "-"),
                "ontology": "registry",
                "classes": [clinic.iri[key], registry.iri[key]],
                "dependents": dependents(key),
                "wrong": [[registry.iri[key], RDFS + "subClassOf", registry.iri[p]] for p in wrong],
                "summary": summary,
            }
            for key, (wrong, summary) in sorted(ERRATA.items())
        ]
        + [
            {
                "id": "shock-homonym",
                "ontology": "both",
                "classes": [clinic.iri[HOMONYM[0]], registry.iri[HOMONYM[1]]],
                "dependents": [],
                "wrong": [],
                "summary": HOMONYM[2],
            }
        ],
        "data_errors": data_errors,
        "scenario": scenario,
    }
    files["bundle.json"] = json.dumps(manifest, indent=1, ensure_ascii=False) + "\n"
    return files


def case_reports(
    c: dict[str, Concept], clinic: Side, registry: Side, rng: SplitMix64, n: int
) -> tuple[str, list[dict[str, str]]]:
    """Case reports coded with either ontology, with injected errors, as Turtle."""
    t = Turtle({"case": CASE, "c": CASES, "pt": PATIENTS, "clinic": CLINIC, "rd": REGISTRY, "xsd": XSD})
    tops = {"disease", "injury", "infectious_disease", "viral_infection", "bacterial_infection"}

    def codes(side: Side) -> list[str]:
        keys = descendants("disease", side) | descendants("injury", side)
        return sorted(k for k in keys if k not in tops and k != "appendix")

    clinic_codes, registry_codes = codes(clinic), codes(registry)
    # Registry cases coded with the classes the scenario touches, so that the curators' work shows.
    pinned = ["tuberculosis", "tuberculosis", "tuberculosis", "chemical_pneumonitis", "chemical_pneumonitis"]
    pinned += ["electric_shock", "electric_shock", "appendix"]
    plans: list[tuple[str, str]] = []
    for i in range(n):
        source = "registry" if i % 2 else "clinic"
        if source == "registry" and pinned:
            key = pinned.pop(0)
        else:
            key = rng.choice(registry_codes if source == "registry" else clinic_codes)
        plans.append((source, key))
    order = list(range(n))
    rng.shuffle(order)
    plans = [plans[i] for i in order]
    story = {"tuberculosis", "chemical_pneumonitis", "electric_shock", "appendix"}
    candidates = [i for i, (_, key) in enumerate(plans) if key not in story]
    rng.shuffle(candidates)
    errors: dict[int, str] = {}
    for k, i in enumerate(sorted(candidates[: 2 * len(CASE_ERRORS) - 4])):
        errors[i] = CASE_ERRORS[k % len(CASE_ERRORS)][0]
    data_errors: list[dict[str, str]] = []
    anatomy = sorted(descendants("organ", clinic))
    for i, (source, key) in enumerate(plans):
        side = registry if source == "registry" else clinic
        number = f"{i + 1:04d}"
        case_iri = CASES + number
        patient_iri = PATIENTS + number
        error = errors.get(i)
        diagnosis = side.iri[key]
        site = side.iri.get(c[key].loc) if c[key].loc else None
        month = 1 + rng.below(23)
        year, month = 2025 + (month - 1) // 12, 1 + (month - 1) % 12
        onset = f"{year}-{month:02d}-{1 + rng.below(28):02d}"
        birth = 1932 + rng.below(88)
        sex = rng.choice(("female", "male", "female", "male", "female", "male", "unknown"))
        case_id = f"C-{number}"
        pairs: list[tuple[str, str]] = [("a", "case:Case")]
        if error == "bad_case_id":
            case_id = f"c{number[1:]}"
        pairs.append(("case:caseId", t.string(case_id)))
        if error != "missing_patient":
            pairs.append(("case:patient", t.iri(patient_iri)))
        if error == "anatomy_as_diagnosis":
            diagnosis = clinic.iri[rng.choice(anatomy)]
        elif error == "unknown_code":
            diagnosis = REGISTRY + "R99999"
        pairs.append(("case:diagnosis", t.iri(diagnosis)))
        if error == "two_diagnoses":
            other = rng.choice([k for k in (registry_codes if source == "registry" else clinic_codes) if k != key])
            pairs.append(("case:diagnosis", t.iri(side.iri[other])))
        if error == "disease_as_site":
            site = clinic.iri[rng.choice(clinic_codes)]
        if site is not None:
            pairs.append(("case:site", t.iri(site)))
        if error == "invalid_date":
            onset = f"{year}-02-30"
        if error != "missing_onset":
            pairs.append(("case:onset", t.string(onset, datatype="xsd:date")))
        pairs.append(("case:source", t.string(source)))
        t.subject(t.iri(case_iri), pairs)
        if error != "missing_patient":
            if error == "birth_year":
                birth = 1850 + rng.below(40)
            if error == "bad_sex":
                sex = rng.choice(("M", "F", "x"))
            t.subject(
                t.iri(patient_iri),
                [("a", "case:Patient"), ("case:birthYear", str(birth)), ("case:sex", t.string(sex))],
            )
        if error is not None:
            summary = dict(CASE_ERRORS)[error]
            focus = patient_iri if error in ("birth_year", "bad_sex") else case_iri
            data_errors.append({"case": case_iri, "focus": focus, "kind": error, "summary": summary})
        if key == "appendix":
            data_errors.append(
                {
                    "case": case_iri,
                    "focus": case_iri,
                    "kind": "masked_anatomy_as_diagnosis",
                    "summary": "coded with the registry's Vermiform appendix, which the registry files under "
                    "digestive system diseases (erratum appendix): the error shows once the registry is fixed",
                }
            )
    banner = (
        "Case reports coded with the clinic's or the registry's classes (synthetic).\n"
        "Generated by scripts/ontology_studio_data.py. Do not edit by hand."
    )
    return t.text(banner), data_errors


def curator_scenario(c: dict[str, Concept], clinic: Side, registry: Side) -> dict[str, Any]:
    sub, disjoint = RDFS + "subClassOf", OWL + "disjointWith"
    r, a = registry.iri, clinic.iri

    def correspondence(key: str, who: str, confidence: float) -> dict[str, Any]:
        return {
            "source": a[key],
            "target": r[key],
            "relation": "=",
            "kind": "class",
            "confidence": confidence,
            "curator": who,
        }

    fix_tb = {
        "message": "Tuberculosis is a bacterial infection",
        "remove": [[r["tuberculosis"], sub, r["viral_infection"]]],
        "add": [[r["tuberculosis"], sub, r["bacterial_infection"]]],
    }
    return {
        "branches": ["alice", "bob"],
        "alice": [
            fix_tb,
            {"message": "Accept Tuberculosis = TB", "accept": [correspondence("tuberculosis", "alice", 1.0)]},
            {
                "message": "Every pneumonia is an infectious disease",
                "add": [[r["pneumonia"], sub, r["infectious_disease"]]],
                "revert_after_merge": True,
            },
        ],
        "bob": [
            dict(fix_tb),
            {"message": "Accept Tuberculosis = TB", "accept": [correspondence("tuberculosis", "bob", 0.95)]},
            {
                "message": "The vermiform appendix is an organ",
                "remove": [[r["appendix"], sub, r["digestive_disease"]]],
                "add": [[r["appendix"], sub, r["organ"]]],
            },
            {"message": "Accept Appendix = Vermiform appendix", "accept": [correspondence("appendix", "bob", 1.0)]},
            {
                "message": "Chemical pneumonitis is not infectious",
                "add": [[r["chemical_pneumonitis"], disjoint, r["infectious_disease"]]],
            },
        ],
        "notes": {
            "conflict": "Both curators accept Tuberculosis = TB with different provenance: the three-way merge "
            "reports one conflict on that triple; the identical fixes of the registry merge cleanly.",
            "semantic": "Alice's 'every pneumonia is infectious' and Bob's 'chemical pneumonitis is not "
            "infectious' merge without a conflict, but together make chemical pneumonitis unsatisfiable.",
        },
    }


SHAPES = """\
# SHACL shapes for the Ontology Studio's case reports (synthetic, seed {seed}).
# Generated by scripts/ontology_studio_data.py. Do not edit by hand.
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix clinic: <http://clinic.example/onto#> .
@prefix case: <http://cases.example/ns#> .
@prefix shape: <http://cases.example/shapes#> .

shape:Case a sh:NodeShape ;
    sh:targetClass case:Case ;
    sh:property [
        sh:path case:caseId ; sh:minCount 1 ; sh:maxCount 1 ;
        sh:datatype xsd:string ; sh:pattern "^C-[0-9]{{4}}$" ;
        sh:message "A case has one ID of the form C-0000."@en ;
    ] ;
    sh:property [
        sh:path case:patient ; sh:minCount 1 ; sh:maxCount 1 ; sh:class case:Patient ;
        sh:message "A case names one patient."@en ;
    ] ;
    sh:property [
        sh:path case:onset ; sh:minCount 1 ; sh:maxCount 1 ; sh:datatype xsd:date ;
        sh:message "A case has one onset date."@en ;
    ] ;
    sh:property [
        sh:path case:diagnosis ; sh:minCount 1 ; sh:maxCount 1 ; sh:nodeKind sh:IRI ;
        sh:node shape:DiagnosisCode ;
        sh:message "A case has one diagnosis, a disease or injury of the clinic (also through the alignment)."@en ;
    ] ;
    sh:property [
        sh:path case:site ; sh:maxCount 1 ; sh:nodeKind sh:IRI ;
        sh:node shape:AnatomyCode ;
        sh:message "The site of a case is an anatomical entity (also through the alignment)."@en ;
    ] ;
    sh:property [
        sh:path case:source ; sh:minCount 1 ; sh:in ( "clinic" "registry" ) ;
    ] .

shape:Patient a sh:NodeShape ;
    sh:targetClass case:Patient ;
    sh:property [
        sh:path case:birthYear ; sh:maxCount 1 ; sh:datatype xsd:integer ;
        sh:minInclusive 1900 ; sh:maxInclusive 2026 ;
        sh:message "A birth year lies between 1900 and 2026."@en ;
    ] ;
    sh:property [
        sh:path case:sex ; sh:minCount 1 ; sh:maxCount 1 ; sh:in ( "female" "male" "unknown" ) ;
        sh:message "Sex is coded as female, male or unknown."@en ;
    ] .

# A code is a disease (or an injury) when the class hierarchy leads to the clinic's root, also
# across the correspondences of the alignment (owl:equivalentClass in either direction).
shape:DiagnosisCode a sh:NodeShape ;
    sh:or (
        [ sh:path [ sh:zeroOrMorePath [ sh:alternativePath (
              rdfs:subClassOf owl:equivalentClass [ sh:inversePath owl:equivalentClass ] ) ] ] ;
          sh:hasValue clinic:Disease ]
        [ sh:path [ sh:zeroOrMorePath [ sh:alternativePath (
              rdfs:subClassOf owl:equivalentClass [ sh:inversePath owl:equivalentClass ] ) ] ] ;
          sh:hasValue clinic:Injury ]
    ) .

shape:AnatomyCode a sh:NodeShape ;
    sh:property [
        sh:path [ sh:zeroOrMorePath [ sh:alternativePath (
            rdfs:subClassOf owl:equivalentClass [ sh:inversePath owl:equivalentClass ] ) ] ] ;
        sh:hasValue clinic:AnatomicalEntity ;
    ] .

# Curation hygiene: every class has a preferred label (a warning, not a violation).
shape:ClassLabel a sh:NodeShape ;
    sh:targetClass owl:Class ;
    sh:severity sh:Warning ;
    sh:or (
        [ sh:path rdfs:label ; sh:minCount 1 ]
        [ sh:path skos:prefLabel ; sh:minCount 1 ]
    ) ;
    sh:message "A class has a label (rdfs:label or skos:prefLabel)."@en .
"""


def write(files: dict[str, str], out: Path) -> None:
    out.mkdir(parents=True, exist_ok=True)
    for name, text in files.items():
        (out / name).write_text(text, encoding="utf-8", newline="\n")


def check(files: dict[str, str], out: Path) -> list[str]:
    """The files of `out` that differ from `files` (or are missing, or extra)."""
    problems = []
    for name, text in sorted(files.items()):
        path = out / name
        if not path.is_file():
            problems.append(f"{path} is missing")
        elif path.read_bytes() != text.encode():
            problems.append(f"{path} differs from the generator's output")
    if out.is_dir():
        for path in sorted(out.iterdir()):
            if path.name not in files:
                problems.append(f"{path} is not generated by this script")
    return problems


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED)
    ap.add_argument("--cases", type=int, default=DEFAULT_CASES)
    ap.add_argument("--out", type=Path, default=OUT)
    ap.add_argument("--check", action="store_true", help="compare with the files in --out instead of writing")
    args = ap.parse_args(argv)
    if args.cases < 2 * len(CASE_ERRORS) + 16:
        ap.error(f"--cases must be at least {2 * len(CASE_ERRORS) + 16}")
    files = generate(args.seed, args.cases)
    if args.check:
        problems = check(files, args.out)
        for p in problems:
            print(f"error: {p}", file=sys.stderr)
        if problems:
            print("run `python scripts/ontology_studio_data.py` to regenerate the bundle", file=sys.stderr)
            return 1
        print(f"{args.out}: {len(files)} files up to date (seed {args.seed})")
        return 0
    write(files, args.out)
    print(f"wrote {len(files)} files to {args.out} (seed {args.seed})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
